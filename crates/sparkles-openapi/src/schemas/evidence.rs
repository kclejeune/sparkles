//! Typed evidence profile schemas (shared with MCP via `evidence_schemas()`).

use super::*;

const KINDS: [&str; 16] = [
    "SourceRevision",
    "Rendition",
    "Passage",
    "EvidenceRef",
    "Claim",
    "EvidenceLink",
    "Assessment",
    "Note",
    "Decision",
    "Task",
    "ReviewDecision",
    "IdentityProposal",
    "AcceptanceSupport",
    "Withdrawal",
    "Projection",
    "ResolutionMap",
];

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    let graphs = |d: &str| strings().desc(d);
    let uid = |d: &str| uuid().desc(d);
    let dt = |d: &str| date_time().desc(d);
    let commit = |d: &str| int0().desc(d);
    let digest = |d: &str| string().pattern("^sha256:[0-9a-f]{64}$").desc(d);
    let key = |d: &str| str_len(1, 256).desc(d);
    let iri = |d: &str| string().desc(d);
    let kinds = || string_enum(&KINDS);
    let policy_map = |val: J, d: &str| {
        map_of(val)
            .max_props(64)
            .extra(
                "propertyNames",
                json!({ "pattern": "^[a-z0-9][a-z0-9-]{0,63}$" }),
            )
            .desc(d)
    };
    let dry_run = || {
        closed_schema! {
            *"wouldCommit": boolean(),
            *"inserted": int(),
            *"deleted": int(),
            *"error": or_null(string()),
        }
    };
    let record_ref = |d: &str| {
        closed_schema! {
            "key": string() => "A record of this batch, by its key.",
            "iri": string() => "An existing authenticated record, by its IRI.",
        }
        .extra("minProperties", 1)
        .max_props(1)
        .desc(d)
    };
    let method = || closed_schema! { *"method": iri("The method's IRI."), *"version": key("The method's version.") };
    let content = |d: &str| {
        closed_schema! {
            "text": string() => "Retained UTF-8 text.",
            "base64": string() => "Retained bytes in base64.",
            "digest": digest("The digest of content that is not retained."),
        }
        .extra("minProperties", 1)
        .max_props(1)
        .desc(d)
    };
    let confidence = || {
        closed_schema! {
            *"scale": iri("The declared scale, such as `urn:x-sparkles:evidence:ZeroToOne`."),
            *"value": string() => "An N-Triples literal, or a decimal such as `0.8`.",
            *"evaluator": iri("Who evaluated it."),
            "method": method(),
        }
    };
    let terms = || {
        map_of(strings()).desc("Domain scope: predicate IRIs to N-Triples terms. Profile, PROV-O and structural predicates are refused.")
    };
    let claim_terms = || {
        map_of(strings()).desc("Domain scope: predicate IRIs to N-Triples terms. Profile, valid-time, PROV-O and structural predicates are refused. A claim's validity uses its validity member.")
    };
    let boundary = || {
        closed_schema! {
            *"kind": string_enum(&["known", "unknown", "unbounded"]),
            "earliest": dt("A known boundary's earliest possible instant, inclusive, with an explicit offset."),
            "latest": dt("A known boundary's latest possible instant, inclusive, with an explicit offset."),
            "precision": iri("A known boundary's source precision, such as urn:x-sparkles:valid-time:Day."),
            "sourceValue": string() => "The source's original expression. A known boundary requires it.",
        }
        .desc("A known boundary has earliest, latest, precision and sourceValue. An unknown or unbounded boundary has no instants or precision.")
    };
    let validity = || {
        closed_schema! {
            *"start": boundary(),
            *"end": boundary(),
            *"normalization": closed_schema! {
                *"status": string_enum(&["normalized", "unresolved", "unsupportedCalendar", "unsupportedPrecision", "indeterminateOrder", "nonexistentLocalTime"]),
                *"method": iri("The normalization method."),
                *"methodVersion": string() => "The method's version. It cannot be empty.",
                *"calendar": iri("The calendar. Normalized values use urn:x-sparkles:valid-time:Gregorian."),
                "timezonePolicy": string() => "The declared timezone policy. It cannot be empty.",
                "tzdbVersion": string() => "The pinned timezone database version. It cannot be empty.",
                "foldChoice": string_enum(&["earlier", "later"]) => "The choice for an ambiguous local time. It requires timezonePolicy and tzdbVersion.",
            },
        }
        .desc("The claim's C27 validity record, a half-open interval written with the claim and covered by its record digest. The latest start must precede the earliest end of two known boundaries.")
    };
    let changed = || {
        let change = || {
            array(closed_schema! {
                *"output": iri("The output graph."),
                *"triple": string() => "The projected triple in N-Triples.",
            })
        };
        closed_schema! {
            *"supportsAdded": strings(),
            *"supportsEnded": strings(),
            *"inserted": change(),
            *"removed": change(),
            "map": closed_schema! {
                *"policy": iri("The matching policy."),
                *"revision": iri("The resolution map revision the operation published."),
                *"number": int(),
                *"previous": or_null(string()) => "The revision it follows, whose consumers may need review.",
                *"decisionsAdded": strings(),
                *"decisionsEnded": strings(),
                *"entities": strings() => "The entities whose selected entity changed.",
            } => "A review under a matching policy that changed which accepted decisions its resolution map follows.",
        }
        .desc("The supports, projected triples and resolution map the operation changed, for consumers that track dependent results. Empty for a replay.")
    };

    put_closed! { put, "EvidenceSettings", "The evidence settings of a dataset, as `evidence.json` format 1 holds them.", "evidence-settings" => {
        *"format": const_val(1),
        *"profile": const_val(1),
        *"enabled": boolean(),
        *"sourceRecords": graphs("Graphs of source revisions, renditions and passages."),
        *"proposals": graphs("Graphs of claim occurrences, evidence references and evidence links."),
        "decisions": graphs("Graphs of review decisions."),
        "supports": graphs("Graphs of acceptance supports, which own projected triples."),
        "identity": graphs("Graphs of identity proposals and resolution maps."),
        "projections": graphs("Dedicated graphs of accepted projections, with no other role."),
        "matchingPolicies": policy_map(
            closed_schema! {
                *"version": int1() => "Raised whenever the policy's meaning changes.",
                *"boundary": graphs("The identity, sourceRecords and proposals graphs whose records the policy's reviews may use. At least one is an identity graph."),
                *"decisions": string() => "The decisions graph the policy's reviews append to.",
                *"maps": string() => "The identity graph that holds the policy's resolution map revisions.",
                *"output": string() => "The projection graph that holds the current resolution map.",
            },
            "Named matching policies of identity proposals. Their names are distinct from the review policies' names, and the two kinds together hold at most 64 policies.",
        ),
        "policies": policy_map(
            closed_schema! {
                *"version": int1() => "Raised whenever the policy's meaning changes.",
                *"admittedKinds": array(string_enum(&["reported", "observation", "hypothesis", "preference"])) => "The claim kinds the policy can admit. Only positive claims are admitted.",
                "requiredScope": graphs("Scope predicates an admitted claim must carry."),
                *"conflicts": string_enum(&["refuse", "admitLabelled"]),
                *"boundary": graphs("The sourceRecords and proposals graphs whose records the policy's reviews may use."),
                *"decisions": string() => "The decisions graph the policy's reviews append to.",
                *"supports": string() => "The supports graph that owns the policy's projected triples.",
                *"output": string() => "The projection graph the policy writes.",
            },
            "Named review policies of claims and assessments.",
        ),
    }};
    put_closed! { put, "EvidenceSettingsStatus", "Recorded evidence settings and the protection they have now.", "evidence-settings" => {
        *"settings": sref("EvidenceSettings"),
        *"digest": or_null(string()) => "The SHA-256 digest of `evidence.json`, `null` before the first configuration.",
        *"revision": int() => "The revision of the managed-graph registry, 0 when there is none.",
        *"managed": graphs("Role graphs that ordinary writes cannot change."),
        *"detached": graphs("Role graphs that an administrator detached."),
    }};
    put_closed! { put, "EvidenceHold", "A durable source hold that keeps commits readable.", "evidence-holds" => {
        *"id": uid("The hold's identity."),
        *"owner": string_enum(&["evidence"]) => "The profile that holds the commits.",
        *"created": dt("When the hold was acquired."),
        "forDatasetId": uid("The dataset whose operation acquired this hold, when it differs from this dataset."),
        *"commits": array(closed_schema! {
            *"branch": or_null(string()) => "The branch's name, `null` once it is deleted.",
            *"branchId": uid("The branch's identity."),
            *"commit": commit("The commit's sequence number."),
        }) => "The held commits, sorted by branch identity and commit.",
    }};
    put_closed! { put, "EvidenceHoldRequest", "The commits a new source hold keeps.", "evidence-holds" => {
        "id": uid("The hold's identity. A random one when absent."),
        *"commits": array(closed_schema! {
            "branch": string() => "The branch by name. `main` when neither member is present.",
            "branchId": uid("The branch by identity, as an evidence reference names it."),
            *"commit": commit("The commit's sequence number."),
        }).min_items(1).max_items(65536) => "The commits to keep readable.",
    }};
    put_closed! { put, "EvidenceHoldList", "A page of the evidence holds, by id.", "evidence-holds" => {
        *"holds": sref_array("EvidenceHold"),
        *"next": or_null(uuid()) => "The `after` of the next page, `null` on the last.",
        *"heldCommits": int() => "The commits all the evidence holds name together.",
        *"maxCommits": int() => "The most commits the dataset's holds may name together.",
    }};
    put_closed! { put, "EvidenceDetach", "The graph to stop protecting.", "evidence-settings" => {
        *"graph": string() => "A protected graph of the settings' roles.",
    }};
    put_closed! { put, "EvidenceReauthenticateRequest", "Administered re-authentication request for records of an earlier protection.", "evidence-settings" => {
        *"graph": string() => "The protected evidence record graph to reconcile.",
        "branch": string() => "The target branch name. `main` when absent.",
        "records": array(closed_schema! {
            *"iri": string() => "The record IRI to verify and vouch for.",
            "recordDigest": digest("Optional expected `ev:recordDigest` that the record must match."),
        }).min_items(1).max_items(10000) => "Specific records to verify and re-authenticate. Omit to reconcile every profile record in `graph`.",
        "ifHead": commit("Commit only while the target branch head equals this commit."),
        "idempotencyKey": key("Replays the first reconciliation receipt when repeated with the same payload."),
        "dryRun": boolean() => "Verify and preview the changes without committing.",
        "message": string() => "Optional commit message.",
    }};
    put_closed! { put, "EvidenceReauthenticateResult", "Result of an administered evidence re-authentication reconciliation.", "evidence-settings" => {
        *"operation": string() => "The audit `ev:Operation` IRI in the reconciled graph.",
        *"graph": string() => "The reconciled evidence record graph.",
        *"committed": boolean() => "Whether this call published a commit.",
        *"replayed": boolean() => "Whether an earlier idempotent operation's receipt was returned.",
        *"commit": commit("The publishing commit, the first commit on a replay, or the branch head on a dry run or no-op."),
        *"branchId": uid("The reconciled branch's UUID."),
        *"records": array(closed_schema! {
            *"iri": string(),
            *"kind": kinds(),
            *"recordDigest": digest("The verified `ev:recordDigest`."),
            *"receipt": string() => "The record's preserved `ev:availabilityReceipt` operation IRI.",
            *"alreadyAuthenticated": boolean() => "Whether the record already carried the graph's current protection nonce.",
        }) => "Every verified record of the reconciliation.",
        "dryRun": dry_run(),
    }};
    put_closed! { put, "EvidenceResolveRequest", "Evidence references to verify at their exact retained views.", "evidence-resolution" => {
        *"references": array(closed_schema! {
            *"key": key("The caller's unique name of the reference, which an answer names."),
            "storedFact": closed_schema! {
                *"datasetId": uid("The dataset by identity, never by name."),
                *"branchId": uid("The branch by identity: the dataset's id for `main`."),
                *"commit": commit("The exact commit of the branch that the fact is read at."),
                "graph": or_null(string()) => "The named graph's IRI. Absent or `null` for the default graph.",
                *"triple": string() => "The expected triple as one N-Triples 1.2 statement without its final `.`.",
                "reifier": string() => "A stable reifier IRI that reifies the triple in the graph at the commit. Required when the triple has blank nodes.",
                "importMap": string() => "A source import's blank-node mapping. Refused as `unanchored-evidence` by this release.",
            },
            "record": closed_schema! {
                *"iri": string() => "The record's IRI.",
                "kinds": array(kinds()) => "The kinds the record may have. Any profile kind when absent.",
                "contentDigest": digest("The content digest the record must carry."),
            },
        }).max_items(10000) => "The references, verified in order. Each names exactly one of `storedFact` and `record`.",
    }};
    put_closed! { put, "EvidenceResolveResult", "The verified evidence references.", "evidence-resolution" => {
        *"resolved": array(closed_schema! {
            *"key": string(),
            "storedFact": closed_schema! {
                *"datasetId": uid("The dataset's identity."),
                *"branchId": uid("The branch the reference names."),
                *"commit": commit("The commit the fact was verified at."),
                *"servedBy": uid("The branch whose history served the commit: the named branch, or the upstream that serves a commit at or below its starting point."),
                *"graph": or_null(string()),
                *"reifier": or_null(string()),
            },
            "record": closed_schema! {
                *"iri": string(),
                *"kind": kinds(),
                *"graph": string() => "The protected evidence graph that holds the record.",
                *"receipt": closed_schema! {
                    *"iri": string(),
                    *"datasetId": uid("The dataset the record was published in."),
                    *"branchId": uid("The branch it was published on."),
                    *"commit": commit("The commit that published it."),
                },
                *"contentDigest": or_null(digest("The record's content digest.")),
                *"recordDigest": or_null(digest("The digest of the record's immutable content that its typed writer recorded.")),
                *"span": or_null(closed_schema! {
                    *"rendition": string(),
                    *"start": commit("The first selected code point."),
                    *"end": commit("The code point after the selection."),
                    *"textDigest": digest("The digest of the selected text."),
                }),
            },
        }) => "Every reference, verified, in request order.",
    }};
    put_closed! { put, "EvidenceProposal", "One batch of evidence records. At most 1,000 claims, 10,000 links, 1,000 identity proposals and 16 MiB of decoded input.", "evidence-proposals" => {
        "dryRun": boolean() => "Check and preview the write without committing it or holding commits.",
        "ifHead": commit("Publish only while this commit is the branch head, else `409 head-changed`."),
        "idempotencyKey": key("Makes a retry with the same payload answer the first receipt. The operation IRI is derived from the dataset, the caller and the key."),
        "sourceGraph": iri("The source-record graph, needed when the settings name more than one."),
        "proposalGraph": iri("The proposal graph, needed when the settings name more than one."),
        "identityGraph": iri("The identity graph of the batch's identity proposals, needed when the settings name more than one."),
        "message": string() => "The commit message.",
        "revisions": array(closed_schema! {
            *"key": key("The record's key in this batch."),
            *"source": iri("The continuing source identity."),
            *"sourceKey": key("The importer's stable source key."),
            "upstreamVersion": key("The upstream version identifier."),
            *"content": content("The revision's bytes or their digest."),
            "expectedDigest": digest("The digest the retained bytes must have."),
            "locators": strings(),
            "reportedRights": strings(),
            "publishedAt": dt("The source's publication time, with an explicit offset."),
            "reportedAvailableAt": dt("An attributed allegation of earlier availability."),
            "upstreamRevisions": array(record_ref("An upstream revision.")),
            "families": strings(),
            "wasRevisionOf": record_ref("The predecessor source revision this revision supersedes, written as `prov:wasRevisionOf`."),
        }),
        "renditions": array(closed_schema! {
            *"key": key("The record's key in this batch."),
            *"revision": record_ref("The revision it represents."),
            *"occurrenceKey": key("The rendition's key within its revision."),
            *"conversion": method(),
            *"mediaType": string(),
            "language": string(),
            *"content": content("Normalized `text`, retained bytes or a digest."),
            "expectedDigest": digest("The digest the content must have."),
        }),
        "passages": array(closed_schema! {
            *"key": key("The record's key in this batch."),
            *"revision": record_ref("The rendition's revision."),
            *"rendition": record_ref("A rendition of this batch with normalized text."),
            *"occurrenceKey": key("The passage's key within its rendition."),
            *"start": commit("The first selected Unicode code point."),
            *"end": commit("The code point after the selection."),
            *"textDigest": digest("The digest of the selected text."),
            "quote": string(),
        }),
        "references": array(closed_schema! {
            *"key": key("The record's key in this batch."),
            *"occurrenceKey": key("The reference's key within what it references."),
            "storedFact": any_obj() => "A stored fact in the form of `EvidenceResolveRequest`. Its commit is held for the operation.",
            "passage": closed_schema! {
                *"revision": record_ref("The passage's revision."),
                *"rendition": record_ref("The passage's rendition."),
                *"passage": record_ref("A passage of this batch."),
            },
            "structured": closed_schema! {
                *"revision": record_ref("A retained JSON revision of this batch."),
                *"pointer": string() => "An RFC 6901 JSON Pointer.",
                *"method": method(),
                *"valueDigest": digest("The digest of the selected value."),
            },
        }),
        "claims": array(closed_schema! {
            *"key": key("The record's key in this batch."),
            *"occurrenceKey": key("The claim's key within its revision."),
            *"revision": record_ref("The source revision that states it."),
            *"proposition": string() => "One N-Triples 1.2 triple without its final `.` and without blank nodes. It is described, never asserted.",
            *"kind": string_enum(&["reported", "observation", "hypothesis", "preference"]),
            *"polarity": string_enum(&["positive", "negative", "uncertain"]),
            *"author": iri("The attributed source author, not the authenticated caller."),
            "scope": claim_terms(),
            "confidence": closed_schema! { "source": confidence(), "extraction": confidence(), "analyst": confidence() },
            "validity": validity(),
        }),
        "links": array(closed_schema! {
            *"key": key("The record's key in this batch."),
            *"occurrenceKey": key("The link's key within its target."),
            *"target": record_ref("A claim, assessment or identity proposal."),
            *"evidence": record_ref("An evidence reference."),
            *"relation": string_enum(&["supports", "contradicts", "mentions"]),
            *"author": iri("Who made the judgment."),
        }),
        "assessments": array(closed_schema! {
            *"key": key("The record's key in this batch."),
            *"occurrenceKey": key("The assessment's key within its target."),
            *"target": record_ref("A claim, assessment or identity proposal."),
            *"conclusion": string() => "An N-Triples term.",
            *"method": method(),
            *"configurationDigest": digest("The digest of the method's configuration."),
            *"evaluatedAt": dt("The evaluation time, with an explicit offset."),
            *"evaluator": iri("The attributed evaluator."),
            "confidence": confidence(),
            "scope": terms(),
            "inputs": array(record_ref("A claim, assessment, identity proposal, source revision, review decision, acceptance support or resolution map revision.")).max_items(64) => "The records the evaluation consumed, each once, written as `prov:used`.",
        }),
        "identities": array(closed_schema! {
            *"key": key("The record's key in this batch."),
            *"occurrenceKey": key("The proposal's key within its set of entities."),
            *"entities": strings().min_items(2).max_items(64) => "The exact entity IRIs, distinct, in any order.",
            *"relation": string_enum(&["possibleMatch", "distinctEntities"]),
            "preferredEntity": iri("For a possible match, the entity it prefers as its cluster's selected entity, one of `entities`."),
            *"author": iri("The attributed proposer."),
            "method": method(),
        }),
    }};
    put_closed! { put, "EvidenceProposalResult", "The outcome of a claims proposal.", "evidence-proposals" => {
        *"operation": iri("The operation, which is every record's availability receipt."),
        *"committed": boolean() => "Whether this request published a commit.",
        *"replayed": boolean() => "Whether the idempotency key had published the same payload, whose receipt this is.",
        *"commit": commit("The publishing commit, the first one for a replay, or the head for a dry run."),
        *"branchId": uid("The branch the commit published on."),
        *"firstAvailableAt": or_null(string()) => "The commit's time, the first availability of its source revisions. `null` for a dry run.",
        *"hold": or_null(uuid()) => "The UUID shared by the source holds of this operation in the referenced datasets.",
        *"records": array(closed_schema! {
            *"key": string(),
            *"kind": kinds(),
            *"iri": string(),
            *"graph": string(),
            *"recordDigest": digest("The digest of the record's immutable content."),
            *"existing": boolean() => "An earlier operation had published the record with equal content, so this one did not write it again.",
        }),
        "dryRun": dry_run(),
    }};
    put_closed! { put, "EvidenceReview", "Review decisions under one policy.", "evidence-reviews" => {
        *"policy": string() => "The name of a review policy or a matching policy of the evidence settings.",
        *"policyVersion": int() => "The policy version the reviewer saw, else `409 policy-changed`.",
        *"ifHead": commit("The branch head the review was prepared at, else `409 head-changed`. Every read is made at this head."),
        "idempotencyKey": key("Makes a retry with the same payload answer the first receipt."),
        "dryRun": boolean() => "Check and preview the review without committing it.",
        "message": string() => "The commit message.",
        *"decisions": array(closed_schema! {
            *"key": key("The decision's key in this request."),
            *"target": iri("The reviewed claim or assessment, or under a matching policy the reviewed identity proposal."),
            *"targetDigest": digest("The target's record digest as the reviewer saw it, else `409 target-changed`."),
            *"disposition": string_enum(&["accepted", "rejected", "needsEvidence"]),
            "supersedes": iri("The target's current decision under the policy, required when it has one, else `409 decision-superseded`."),
        }),
    }};
    put_closed! { put, "EvidenceReviewResult", "The outcome of a review.", "evidence-reviews" => {
        *"operation": iri("The operation, every decision's availability receipt."),
        *"committed": boolean() => "Whether this request published a commit.",
        *"replayed": boolean() => "Whether the idempotency key had published the same payload, whose receipt this is.",
        *"commit": commit("The publishing commit, the first one for a replay, or the head for a dry run."),
        *"branchId": uid("The branch the commit published on."),
        *"decisions": array(closed_schema! {
            *"key": string(),
            *"iri": string(),
            *"target": string(),
            *"disposition": string_enum(&["accepted", "rejected", "needsEvidence"]),
            *"supersedes": or_null(string()),
            *"support": or_null(string()) => "The acceptance support that owns the projected triple.",
            *"notProjected": or_null(string()) => "Why an acceptance did not project its claim.",
            *"conflicts": strings() => "The contrary links and claims an `admitLabelled` policy admitted the claim against.",
        }),
        *"changed": changed(),
        "mapRevision": or_null(string()) => "The resolution map revision a review under a matching policy published, also for a replay.",
        "dryRun": dry_run(),
    }};
    put_closed! { put, "EvidenceProjectionReconcile", "Reconcile a review policy's accepted projection after a changed protection.", "evidence-reviews" => {
        *"policy": string() => "The name of a review policy of the evidence settings.",
        "policyVersion": int1() => "Optional expected policy version, else `409 policy-changed`.",
        "ifHead": commit("Publish only while this commit is the branch head, else `409 head-changed`."),
        "idempotencyKey": key("Makes a retry with the same payload answer the first receipt."),
        "dryRun": boolean() => "Check and preview the reconciliation without committing it.",
        "message": string() => "The commit message.",
    }};
    put_closed! { put, "EvidenceProjectionReconcileResult", "The outcome of reconciling a review policy's accepted projection.", "evidence-reviews" => {
        *"operation": iri("The reconciliation operation, which is the availability receipt of any fresh projection record it publishes."),
        *"committed": boolean() => "Whether this request published a commit.",
        *"replayed": boolean() => "Whether the idempotency key had published the same payload, whose receipt this is.",
        *"commit": commit("The publishing commit, the first one for a replay, or the head for a dry run."),
        *"branchId": uid("The branch the commit published on."),
        *"policy": iri("The reconciled review policy."),
        *"policyVersion": int1() => "The policy version recorded in the projection record.",
        *"output": iri("The output graph recorded in the projection record."),
        *"projection": iri("The active projection record carrying the current protections, or the projection record selected by the original operation on a replay."),
        *"vouchedSupports": strings() => "The live authenticated acceptance supports vouched for under the current protections, sorted by IRI. Empty on a replay.",
        *"changed": changed(),
        "dryRun": dry_run(),
    }};
    put_closed! { put, "EvidenceWithdrawal", "Claim occurrences to withdraw.", "evidence-reviews" => {
        "ifHead": commit("Publish only while this commit is the branch head, else `409 head-changed`."),
        "idempotencyKey": key("Makes a retry with the same payload answer the first receipt."),
        "dryRun": boolean() => "Check and preview the withdrawal without committing it.",
        "message": string() => "The commit message.",
        *"withdrawals": array(closed_schema! {
            *"key": key("The withdrawal's key in this request."),
            *"target": iri("The withdrawn claim occurrence."),
            *"targetDigest": digest("The claim's record digest, else `409 target-changed`."),
        }),
    }};
    put_closed! { put, "EvidenceWithdrawalResult", "The outcome of a withdrawal.", "evidence-reviews" => {
        *"operation": iri("The operation, every withdrawal's availability receipt."),
        *"committed": boolean() => "Whether this request published a commit.",
        *"replayed": boolean() => "Whether the idempotency key had published the same payload.",
        *"commit": commit("The publishing commit, the first one for a replay, or the head for a dry run."),
        *"branchId": uid("The branch the commit published on."),
        *"withdrawals": array(closed_schema! {
            *"key": string(),
            *"iri": or_null(string()) => "The withdrawal record, `null` when the claim was already withdrawn.",
            *"target": string(),
            *"existing": boolean() => "An earlier withdrawal had already withdrawn the claim.",
        }),
        *"changed": changed(),
        "dryRun": dry_run(),
    }};
    put_closed! { put, "EvidenceIdentities", "Entities to resolve through a matching policy's current resolution map.", "evidence-identities" => {
        *"policy": string() => "The name of a matching policy of the evidence settings.",
        *"entities": strings().min_items(1).max_items(100) => "The entity IRIs to resolve.",
    }};
    put_closed! { put, "EvidenceIdentitiesResult", "What the current resolution map selects for each entity.", "evidence-identities" => {
        *"policy": iri("The matching policy."),
        *"revision": or_null(string()) => "The latest resolution map revision, `null` before the first.",
        *"number": int() => "Its number, 0 before the first.",
        *"commit": commit("The commit the map was read at."),
        *"entities": array(closed_schema! {
            *"entity": string(),
            *"representative": string() => "The entity the map selects, the entity itself when the map does not name it.",
            *"members": strings() => "The members of its cluster, sorted, at most 1,000.",
            *"membersComplete": boolean(),
            *"decisions": strings() => "The current accepted decisions that join the cluster.",
        }),
    }};
    put_closed! { put, "EvidenceIdentitiesRebuild", "Administered rebuild of a matching policy's resolution map in its current boundary.", "evidence-identities" => {
        *"policy": string() => "The name of a matching policy of the evidence settings.",
        "policyVersion": int() => "Optional expected policy version, else `409 policy-changed`.",
        "ifHead": commit("Publish only while this commit is the branch head, else `409 head-changed`."),
        "idempotencyKey": key("Makes a retry with the same payload answer the first receipt."),
        "dryRun": boolean() => "Check and preview the rebuild without committing it.",
        "message": string() => "The commit message.",
    }};
    put_closed! { put, "EvidenceIdentitiesRebuildResult", "The outcome of rebuilding a matching policy's resolution map.", "evidence-identities" => {
        *"operation": iri("The operation, the rebuilt revision's availability receipt."),
        *"committed": boolean() => "Whether this request published a commit.",
        *"replayed": boolean() => "Whether the idempotency key had published the same payload, whose receipt this is.",
        *"commit": commit("The publishing commit, the first one for a replay, or the head for a dry run."),
        *"branchId": uid("The branch the commit published on."),
        *"policy": iri("The matching policy."),
        *"policyVersion": int() => "The matching policy version recorded on the revision.",
        *"revision": iri("The resolution map revision published by the rebuild, also for a replay."),
        *"number": int() => "The revision number, from 1.",
        *"previous": or_null(string()) => "The previous authenticated revision it follows, or `null` when none existed or earlier revisions no longer authenticate.",
        *"boundary": strings() => "The protected identity graphs of the policy's boundary recorded on the revision, sorted.",
        *"changed": changed(),
        "dryRun": dry_run(),
    }};
    put_closed! { put, "EvidenceDependents", "Changed evidence records whose dependent assessments and community reports to find.", "evidence-dependents" => {
        *"changed": strings().min_items(1).max_items(1000) => "The record identities that changed, such as a withdrawn claim, an ended support or the revision a new map revision follows.",
        "transitive": boolean() => "Also find the assessments and community reports that depend on a dependent. Defaults to `false`.",
    }};
    put_closed! { put, "EvidenceDependentsResult", "The assessments and community reports that depend on the changed records, each once at its smallest depth.", "evidence-dependents" => {
        *"commit": commit("The commit the records were read at."),
        *"dependents": array(closed_schema! {
            *"assessment": iri("An authenticated assessment."),
            *"graph": iri("Its proposal graph."),
            *"on": iri("The changed record it depends on, or for a transitive dependent the assessment it depends on."),
            *"dependence": string_enum(&["target", "used"]),
            *"depth": int() => "How many intermediate dependents lie between it and a changed record, 0 for a direct dependent.",
        }),
        *"reports": array(closed_schema! {
            *"report": iri("A community report in a guarded reports graph."),
            *"community": or_null(string()) => "The community the report summarizes, `null` when not recorded.",
            *"graph": iri("Its guarded reports graph."),
            *"on": iri("The changed record its activity used, or for a transitive dependent the assessment or report it depends on."),
            *"dependence": string_enum(&["used"]),
            *"depth": int() => "How many intermediate dependents lie between it and a changed record, 0 for a direct dependent.",
        }),
    }};
}
