use super::*;
use oxrdf::{GraphName, Literal, NamedNode};

fn payload_digest(payload: &[u8]) -> Hash {
    Sha256::digest(payload).into()
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

const STREAM: u128 = 0x51;
const MAIN: u128 = 0xd1;
const PROMOTED: u128 = 0xd2;

fn node(s: &str) -> NamedNode {
    NamedNode::new(s).unwrap()
}

fn quads() -> Vec<(DiffOp, Quad)> {
    let (s, p) = (node("http://e/s"), node("http://e/p"));
    vec![
        (
            DiffOp::Add,
            Quad::new(
                s.clone(),
                p.clone(),
                node("http://e/o"),
                GraphName::DefaultGraph,
            ),
        ),
        (
            DiffOp::Remove,
            Quad::new(s, p, Literal::new_simple_literal("v"), node("http://e/g")),
        ),
    ]
}

fn data(seq: u64) -> DataCommit {
    DataCommit {
        branch_id: id(MAIN),
        commit: CommitInfo {
            seq,
            timestamp_ms: 1_700_000_000_123,
            kind: CommitKind::Update,
            inserted: 1,
            deleted: 1,
            quads: 5,
            generation: 0,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        },
        next_bnode: 9,
        message: Some("hello".into()),
        digest: None,
        merged_from: Some(MergedFrom {
            branch: "topic".into(),
            branch_id: id(0xb1),
            seq: 4,
            resolved: 1,
            flags: 2,
        }),
        bnode_map: Some(BTreeMap::from([(3, 7)])),
        configuration: Some(ConfigurationRef {
            kind: ConfigurationKind::Generation,
            digest: [0xcc; 32],
        }),
        control: Some(b"ctl".to_vec()),
        changes: compute_changes_hash(&quads()),
    }
}

fn settings() -> SettingsUpdate {
    SettingsUpdate {
        previous_tag: String::new(),
        tag: "t1".into(),
        files: BTreeMap::from([
            ("gone.json".into(), None),
            ("prefixes.json".into(), Some(b"{}".to_vec())),
        ]),
        prefixes: BTreeMap::from([
            ("ex".into(), Some("http://e/".into())),
            ("old".into(), None),
        ]),
        managed: None,
        evidence: Some([0xee; 32]),
    }
}

/// The records of `golden.py`, in stream order, with the cut after the term start.
fn golden() -> (Vec<EnvelopeV2>, StreamCut) {
    let mut cut = StreamCut::genesis(id(STREAM), id(MAIN)).unwrap();
    let mut out = Vec::new();
    for (event, body) in [
        (EventV2::DataCommit(data(1)), Body::Changes(quads())),
        (EventV2::SettingsUpdate(settings()), Body::None),
    ] {
        let env = EnvelopeV2::new(cut.next_header().unwrap(), event, body).unwrap();
        cut = cut.follow(&env).unwrap();
        out.push(env);
    }
    let env = term_start(&cut, id(PROMOTED));
    cut = cut.follow(&env).unwrap();
    let at_term = cut.clone();
    let mut header = cut.next_header().unwrap();
    out.push(env);
    for event in [
        EventV2::BranchLifecycle(BranchLifecycle {
            branch_id: id(0xb1),
            ordinal: 1,
            name: "topic".into(),
            op: BranchOp::Create,
            fork: Some(BranchCommit {
                branch_id: id(MAIN),
                seq: 1,
            }),
            upstream: None,
            policy: Some(BTreeMap::from([("protected".into(), vec![1])])),
        }),
        EventV2::ControlOnly(ControlOnly {
            control_seq: 1,
            after_commit: Some(CommitCut {
                dataset_id: id(PROMOTED),
                branch_id: id(PROMOTED),
                seq: 1,
                stream_pos: 1,
                record_hash: out[0].record_hash,
            }),
            frame: b"frame".to_vec(),
        }),
    ] {
        let env = EnvelopeV2::new(header, event, Body::None).unwrap();
        header.stream_pos += 1;
        header.parent_record_hash = env.record_hash;
        out.push(env);
    }
    (out, at_term)
}

fn term_start(cut: &StreamCut, new_id: Uuid) -> EnvelopeV2 {
    let identities = match &cut.term {
        Some(t) => t.identities.clone(),
        None => IdentityMap::genesis(cut.dataset_id),
    }
    .promoted(new_id, cut.heads[&cut.dataset_id], cut.stream_pos)
    .unwrap();
    let lineage = identities.digest().unwrap();
    let mut header = cut.next_header().unwrap();
    header.dataset_id = new_id;
    header.lineage = lineage;
    let term = TermStart {
        previous_dataset_id: cut.dataset_id,
        fork_pos: cut.stream_pos,
        fork_hash: cut.record_hash,
        decision: TermStart::local_decision(
            cut.stream_id,
            cut.dataset_id,
            cut.stream_pos,
            cut.record_hash,
            lineage,
        ),
        identities,
    };
    EnvelopeV2::new(header, EventV2::TermStart(term), Body::None).unwrap()
}

fn wire(envs: &[EnvelopeV2], binary: bool) -> Vec<u8> {
    let mut w = PatchWriter::new(Vec::new(), binary);
    for env in envs {
        write_envelope_v2(&mut w, env).unwrap();
    }
    w.flush().unwrap();
    w.into_inner()
}

/// The digests that `golden.py` computes without any code of the encoder.
#[test]
fn v2_golden_events() {
    let (envs, cut) = golden();
    let payloads = [
        "12d7fc1e6020ef8bec8832dbed85e662bfcdfb3492628b17029c265f80c8a617",
        "98a811c1f1d50d25dae88c5be1d90294114422d517de08b7c19d08b4bb52e0a3",
        "9a58c7ee8a96066512fe7822cc6f7d27df37dcd372ffe550709d499dccbc691d",
        "8410f2aa508dd453d108b9e911ce69d6caa92cdbce5b28862dda24f837d9f127",
        "2a70e0ff555a69dd0dabff9e37c7142614045b2b542a8a7a4cfd4318edc9c5cc",
    ];
    let hashes = [
        "cdf73da02af646ae940fee7b874b02937f3e8d258a6ec81456ed05ab1be002c9",
        "9841fb711a2d776be932d568a8cf7e76ce925b09ccb5a28f106648965ed559b4",
        "14695f27d1472545530099b1b00fc37af9fd5c51405d8c049f80b832798b0efd",
        "71344c2b61b1b1a65b0cf73bf8347e5cd45471655e925bcfc338ccd2458c62ef",
        "64c96635a91c523f9720fcdfc4646cbd010af0156b4cbdcd4dbe382946eaf178",
    ];
    for ((env, payload), hash) in envs.iter().zip(payloads).zip(hashes) {
        let bytes = env.event.payload().unwrap();
        assert_eq!(hex_encode(&payload_digest(&bytes)), payload);
        assert_eq!(env.event.payload_digest().unwrap(), payload_digest(&bytes));
        assert_eq!(hex_encode(&env.record_hash), hash);
        assert_eq!(
            EventV2::from_payload(env.event.tag(), &bytes).unwrap(),
            env.event
        );
        if env.body == Body::None {
            let event = env.encode_event().unwrap();
            assert_eq!(event.len(), EVENT_FIXED + bytes.len());
            let (read, _) = EnvelopeV2::decode_event(&event, &unlimited).unwrap();
            assert_eq!(&read, env);
        }
    }
    let bytes = cut.encode().unwrap();
    assert_eq!(
        hex_encode(&payload_digest(&bytes)),
        "21adc502834bb52cc67d58a08b6d261d2f64029060cd53257beec15b1b7d8189"
    );
    assert_eq!(StreamCut::decode(&bytes).unwrap(), cut);
}

#[test]
fn both_wire_forms_round_trip_and_dispatch() {
    let (envs, _) = golden();
    for binary in [false, true] {
        let bytes = wire(&envs, binary);
        let RecordPage::V2(read) = read_records(&bytes, binary, id(9)).unwrap() else {
            panic!("a format 2 page");
        };
        assert_eq!(read, envs);
        // the format 1 reader refuses the format rather than misreading it
        assert!(matches!(
            super::super::read_envelopes(&bytes[..], binary, id(9)),
            Err(Error::Unsupported(_))
        ));
        // a cut page never yields a partial record
        for cut in (1..bytes.len()).step_by(7) {
            if let Ok(RecordPage::V2(v)) = read_records(&bytes[..cut], binary, id(9)) {
                assert_eq!(v[..], envs[..v.len()]);
                assert!(v.len() < envs.len() || cut + 2 > bytes.len());
            }
        }
    }
    let v1 = ReplicationEnvelope::settings_update(id(MAIN), 1, [0; 32], "t".into(), vec![]);
    let mut w = PatchWriter::new(Vec::new(), false);
    super::super::write_envelope(&mut w, &v1).unwrap();
    assert_eq!(
        read_records(&w.into_inner(), false, id(9)).unwrap(),
        RecordPage::V1(vec![v1])
    );
}

/// The text form of one record, row by row.
#[test]
fn text_wire_is_frozen() {
    let (envs, _) = golden();
    let env = &envs[1];
    let int = "http://www.w3.org/2001/XMLSchema#integer";
    let expected = format!(
        "H replicationFormat \"2\"^^<{int}> .\n\
         H streamId \"{}\" .\n\
         H datasetId \"{}\" .\n\
         H lineage \"{}\" .\n\
         H streamPos \"2\"^^<{int}> .\n\
         H parentRecordHash \"cdf73da02af646ae940fee7b874b02937f3e8d258a6ec81456ed05ab1be002c9\" .\n\
         H clusterIncarnation \"00000000-0000-0000-0000-000000000000\" .\n\
         H fencingEpoch \"0\"^^<{int}> .\n\
         H recordHash \"9841fb711a2d776be932d568a8cf7e76ce925b09ccb5a28f106648965ed559b4\" .\n\
         H variant \"settings-update\" .\n\
         H payload \"{}\" .\n\
         Z .\n",
        id(STREAM),
        id(MAIN),
        hex_encode(&env.header.lineage),
        hex_encode(&env.event.payload().unwrap()),
    );
    assert_eq!(
        String::from_utf8(wire(&envs[1..2], false)).unwrap(),
        expected
    );
    assert_eq!(
        hex_encode(&payload_digest(&wire(&envs, true))),
        "25bce7db2655d57112cbe95311830d6d8507233c8e7684c3a1d7848224ac6e59"
    );
}

#[test]
fn wire_headers_are_strict() {
    let (envs, _) = golden();
    let text = String::from_utf8(wire(&envs[1..2], false)).unwrap();
    let refused = |bad: String| {
        assert_ne!(bad, text);
        let e = read_envelopes_v2(bad.as_bytes(), false).unwrap_err();
        assert!(
            matches!(
                e,
                Error::Corrupt(_) | Error::Unsupported(_) | Error::Diverged(_)
            ),
            "{e}"
        );
    };
    let lines: Vec<&str> = text.lines().collect();
    for i in 0..lines.len() {
        let mut without = lines.clone();
        without.remove(i);
        refused(without.join("\n") + "\n");
        if lines[i].starts_with('H') {
            let mut twice = lines.clone();
            twice.insert(i, lines[i]);
            refused(twice.join("\n") + "\n");
        }
    }
    refused(text.replace("Z .", "H extra \"x\" .\nZ ."));
    refused(text.replace("Z .", "H transfer \"copy\" .\nZ ."));
    refused(text.replace("Z .", "TX .\nTC ."));
    refused(text.replace("\"2\"^^", "\"02\"^^"));
    refused(text.replace("settings-update", "settings-change"));
    refused(text.replace("settings-update", "control-only"));
    refused(text.replace("replicationFormat \"2\"", "replicationFormat \"3\""));
    refused(text.replace("9841fb", "9841FB"));
    refused(text.replace("fencingEpoch \"0\"", "fencingEpoch \"1\""));
}

/// Every field that the record identity covers changes the hash, and nothing else does.
#[test]
fn the_hash_covers_every_field() {
    let cut = StreamCut::genesis(id(STREAM), id(MAIN)).unwrap();
    let header = cut.next_header().unwrap();
    let hash = |c: &DataCommit| {
        header.record_hash(
            1,
            &payload_digest(&EventV2::DataCommit(c.clone()).payload().unwrap()),
        )
    };
    let base = data(1);
    let mut seen = BTreeSet::from([hash(&base)]);
    let edits: [fn(&mut DataCommit); 21] = [
        |c| c.branch_id = id(7),
        |c| c.commit.seq = 2,
        |c| c.commit.timestamp_ms += 1,
        |c| c.commit.kind = CommitKind::Patch,
        |c| c.commit.inserted += 1,
        |c| c.commit.deleted += 1,
        |c| c.commit.quads += 1,
        |c| c.commit.exact = false,
        |c| c.commit.bulk = true,
        |c| c.commit.unvalidated = true,
        |c| c.commit.default_graph = false,
        |c| c.next_bnode += 1,
        |c| c.message = None,
        |c| c.digest = Some([0; 32]),
        |c| c.merged_from.as_mut().unwrap().seq += 1,
        |c| c.merged_from = None,
        |c| c.bnode_map = None,
        |c| c.configuration = None,
        |c| c.configuration.as_mut().unwrap().digest[0] ^= 1,
        |c| c.control = None,
        |c| c.changes[0] ^= 1,
    ];
    for edit in edits {
        let mut c = base.clone();
        edit(&mut c);
        assert!(seen.insert(hash(&c)), "a field is not covered: {c:?}");
    }
    let mut local = base.clone();
    local.commit.generation = 4;
    local.commit.reconstructed = true;
    assert_eq!(hash(&local), hash(&base));

    let digest = [1; 32];
    let edits: [fn(&mut RecordHeader); 7] = [
        |h| h.stream_id = id(1),
        |h| h.dataset_id = id(1),
        |h| h.lineage[0] ^= 1,
        |h| h.stream_pos += 1,
        |h| h.parent_record_hash[0] ^= 1,
        |h| h.cluster_incarnation = id(1),
        |h| h.fencing_epoch = 1,
    ];
    let mut seen = BTreeSet::from([header.record_hash(1, &digest)]);
    for edit in edits {
        let mut h = header;
        edit(&mut h);
        assert!(seen.insert(h.record_hash(1, &digest)));
    }
    assert!(seen.insert(header.record_hash(2, &digest)));
}

#[test]
fn payloads_have_one_encoding() {
    let (envs, _) = golden();
    for env in &envs {
        let tag = env.event.tag();
        let bytes = env.event.payload().unwrap();
        for n in 0..bytes.len() {
            assert!(EventV2::from_payload(tag, &bytes[..n]).is_err());
            // a payload that still decodes after a flipped bit is another event, never a
            // second spelling of this one
            for bit in 0..8 {
                let mut bad = bytes.clone();
                bad[n] ^= 1 << bit;
                if let Ok(event) = EventV2::from_payload(tag, &bad) {
                    assert_eq!(event.payload().unwrap(), bad);
                }
            }
        }
        let mut long = bytes.clone();
        long.push(0);
        assert!(EventV2::from_payload(tag, &long).is_err());
    }
    assert!(matches!(
        EventV2::from_payload(6, &[]),
        Err(Error::Unsupported(_))
    ));
    // a declared length far past the input allocates nothing
    let mut huge = Enc(Vec::new());
    huge.u64(u64::MAX);
    assert!(EventV2::from_payload(2, &huge.0).is_err());
}

/// A bulk commit is one record whether its quads are streamed or its generation is copied.
#[test]
fn bulk_transfer_modes_share_a_hash() {
    let header = StreamCut::genesis(id(STREAM), id(MAIN))
        .unwrap()
        .next_header()
        .unwrap();
    let mut c = data(1);
    let event = EventV2::DataCommit(c.clone());
    assert!(EnvelopeV2::new(header, event.clone(), Body::Copy).is_err());
    assert!(EnvelopeV2::new(header, event, Body::None).is_err());
    c.commit.bulk = true;
    let event = EventV2::DataCommit(c);
    let copied = EnvelopeV2::new(header, event.clone(), Body::Copy).unwrap();
    let mut streamed = EnvelopeV2::new(header, event, Body::Changes(quads())).unwrap();
    assert_eq!(copied.record_hash, streamed.record_hash);
    // the order of the quads does not matter, and their content does
    let Body::Changes(changes) = &mut streamed.body else {
        unreachable!()
    };
    changes.reverse();
    streamed.verify().unwrap();
    let Body::Changes(changes) = &mut streamed.body else {
        unreachable!()
    };
    changes.pop();
    assert!(matches!(streamed.verify(), Err(Error::Diverged(_))));
}

#[test]
fn a_page_follows_its_cut_exactly() {
    let (envs, at_term) = golden();
    let genesis = StreamCut::genesis(id(STREAM), id(MAIN)).unwrap();
    assert_eq!(genesis.follow_page(&envs[..3]).unwrap(), at_term);
    assert!(genesis.follow_page(&envs[1..3]).is_err(), "a hole");
    assert!(at_term.follow_page(&envs[2..3]).is_err(), "a repeat");
    // the later events are valid records that this release does not apply
    assert!(matches!(
        genesis.follow_page(&envs),
        Err(Error::Unsupported(_))
    ));

    // a record under the new identity needs the term start
    let mut header = genesis
        .follow_page(&envs[..2])
        .unwrap()
        .next_header()
        .unwrap();
    header.dataset_id = id(PROMOTED);
    let mut c = data(2);
    c.branch_id = id(PROMOTED);
    let env = EnvelopeV2::new(header, EventV2::DataCommit(c), Body::Changes(quads())).unwrap();
    let before_term = genesis.follow_page(&envs[..2]).unwrap();
    assert!(matches!(before_term.follow(&env), Err(Error::Diverged(_))));

    // wrong branch, and a commit that skips one
    for edit in [
        (|c: &mut DataCommit| c.branch_id = id(5)) as fn(&mut _),
        |c| c.commit.seq = 3,
    ] {
        let mut c = data(2);
        edit(&mut c);
        let env = EnvelopeV2::new(
            before_term.next_header().unwrap(),
            EventV2::DataCommit(c),
            Body::Changes(quads()),
        )
        .unwrap();
        assert!(matches!(before_term.follow(&env), Err(Error::Diverged(_))));
    }

    // settings from another version
    let env = EnvelopeV2::new(
        before_term.next_header().unwrap(),
        EventV2::SettingsUpdate(settings()),
        Body::None,
    )
    .unwrap();
    assert!(matches!(before_term.follow(&env), Err(Error::Diverged(_))));
}

#[test]
fn terms_chain_and_only_advance() {
    let (_, first) = golden();
    let second = first.follow(&term_start(&first, id(0xd3))).unwrap();
    assert_eq!(second.dataset_id, id(0xd3));
    let former = &second.term.as_ref().unwrap().identities.members[0].former;
    assert_eq!(
        former.iter().map(|f| f.id).collect::<Vec<_>>(),
        [id(MAIN), id(PROMOTED)]
    );
    // reusing an earlier identity is refused before a record exists
    assert!(
        first
            .term
            .as_ref()
            .unwrap()
            .identities
            .promoted(id(MAIN), 1, 3)
            .is_err()
    );
    // a fenced term cannot restart, go back or change incarnation
    let fenced = |cut: &StreamCut, new, incarnation, epoch| {
        let mut env = term_start(cut, id(new));
        env.header.cluster_incarnation = id(incarnation);
        env.header.fencing_epoch = epoch;
        env.record_hash = env
            .header
            .record_hash(5, &payload_digest(&env.event.payload().unwrap()));
        cut.follow(&env)
    };
    let t5 = fenced(&first, 0xd3, 0xaa, 5).unwrap();
    for (incarnation, epoch) in [(0xaa, 5), (0xaa, 4), (0xab, 6), (0, 0)] {
        assert!(fenced(&t5, 0xd4, incarnation, epoch).is_err());
    }
    fenced(&t5, 0xd4, 0xaa, 6).unwrap();
}

/// The kind of a configuration reference is part of the payload, and an unknown one is
/// refused rather than resolved as a configuration generation.
#[test]
fn a_configuration_reference_names_its_kind() {
    let bytes = EventV2::DataCommit(data(1)).payload().unwrap();
    let digest = bytes.windows(32).position(|w| w == [0xcc; 32]).unwrap();
    assert_eq!(bytes[digest - 2..digest], [1, 0]);
    let mut other = bytes;
    other[digest - 1] = 1;
    assert!(matches!(
        EventV2::from_payload(1, &other),
        Err(Error::Unsupported(_))
    ));
}

/// A valid predecessor digest and a correct last fork do not let a term start rewrite an
/// earlier identity, its fork, or the head at the fork.
#[test]
fn a_term_start_keeps_the_whole_ancestry() {
    let (_, first) = golden();
    let good = term_start(&first, id(0xd3));
    first.follow(&good).unwrap();
    let edits: [fn(&mut Vec<FormerIdentity>); 5] = [
        |f| f[0].id = id(0xee),
        |f| f[0].end = 0,
        |f| f[0].end_stream_pos = 1,
        |f| {
            f.remove(0);
        },
        |f| f[1].end += 1,
    ];
    for edit in edits {
        let EventV2::TermStart(mut t) = good.event.clone() else {
            unreachable!()
        };
        edit(&mut t.identities.members[0].former);
        let mut header = good.header;
        header.lineage = t.identities.digest().unwrap();
        t.decision = TermStart::local_decision(
            header.stream_id,
            t.previous_dataset_id,
            t.fork_pos,
            t.fork_hash,
            header.lineage,
        );
        assert_eq!(t.identities.predecessor, first.lineage);
        // the record is valid by itself, and only the cut shows what it rewrites
        let bad = EnvelopeV2::new(header, EventV2::TermStart(t), Body::None).unwrap();
        assert!(matches!(first.follow(&bad), Err(Error::Diverged(_))));
    }

    // a cut whose lineage it cannot explain starts no term
    let mut unknown = first.clone();
    (unknown.term, unknown.marker_pos) = (None, 0);
    unknown.check().unwrap();
    assert!(matches!(unknown.follow(&good), Err(Error::Unsupported(_))));
}

/// The decision of a manual promotion follows from its record. A fenced term's decision
/// belongs to the authority that made it.
#[test]
fn a_manual_decision_is_verified() {
    let (_, cut) = golden();
    let good = term_start(&cut, id(0xd3));
    let EventV2::TermStart(mut t) = good.event.clone() else {
        unreachable!()
    };
    t.decision[0] ^= 1;
    let event = EventV2::TermStart(t);
    assert!(EnvelopeV2::new(good.header, event.clone(), Body::None).is_err());
    let mut bad = good.clone();
    bad.event = event.clone();
    bad.record_hash = bad
        .header
        .record_hash(5, &payload_digest(&event.payload().unwrap()));
    assert!(matches!(bad.verify(), Err(Error::Corrupt(_))));
    assert!(cut.follow(&bad).is_err());

    let mut fenced = good.header;
    fenced.cluster_incarnation = id(0xaa);
    fenced.fencing_epoch = 1;
    EnvelopeV2::new(fenced, event, Body::None).unwrap();
}

/// The largest payload that can be written can be read in both wire forms, and one more
/// byte cannot be written.
#[test]
fn the_largest_payload_round_trips() {
    let header = StreamCut::genesis(id(STREAM), id(MAIN))
        .unwrap()
        .next_header()
        .unwrap();
    let event = |len: usize| {
        let mut s = settings();
        s.files = BTreeMap::from([("queries.json".into(), Some(vec![0x5a; len]))]);
        EventV2::SettingsUpdate(s)
    };
    let most = MAX_PAYLOAD - event(0).payload().unwrap().len();
    let env = EnvelopeV2::new(header, event(most), Body::None).unwrap();
    for binary in [false, true] {
        let bytes = wire(std::slice::from_ref(&env), binary);
        let read = read_envelopes_v2(&bytes[..], binary).unwrap();
        assert!(read == [env.clone()], "binary {binary}");
    }
    let long = EnvelopeV2::new(header, event(most + 1), Body::None);
    assert!(matches!(long.err(), Some(Error::Invalid(_))));
}

/// A list of the most entries round-trips, and a longer one is refused by its writer too.
#[test]
fn list_limits_hold_for_the_writer_and_the_reader() {
    let event = |n: u64| {
        let mut c = data(1);
        c.bnode_map = Some((0..n).map(|i| (i, i)).collect());
        EventV2::DataCommit(c)
    };
    let most = event(MAX_ITEMS);
    let bytes = most.payload().unwrap();
    assert!(EventV2::from_payload(1, &bytes).unwrap() == most);
    assert!(matches!(
        event(MAX_ITEMS + 1).payload(),
        Err(Error::Invalid(_))
    ));

    let mut map = IdentityMap::genesis(id(MAIN));
    map.members[0].former = (0..=MAX_ITEMS)
        .map(|i| FormerIdentity {
            id: id(0x1_0000 + u128::from(i)),
            end: i,
            end_stream_pos: i + 1,
        })
        .collect();
    assert!(map.digest().is_err());
    map.members[0].former.pop();
    map.digest().unwrap();
    let mut cut = StreamCut::genesis(id(STREAM), id(MAIN)).unwrap();
    cut.heads
        .extend((0..MAX_ITEMS).map(|i| (id(0x1_0000 + u128::from(i)), 0)));
    assert!(cut.encode().is_err());
}
