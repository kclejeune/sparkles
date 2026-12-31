use super::*;

#[test]
fn removal_checks_cancellation_while_skipping_nonmatching_quads() {
    let ds = Dataset::from_store(sparkles::store::Store::in_memory(
        sparkles::store::StoreOptions {
            union_default_graph: true,
            ..Default::default()
        },
    ));
    let text: String = (0..10_000)
        .map(|i| format!("<urn:s{i}> <urn:p> <urn:o> .\n"))
        .collect();
    ds.load_str(&text, sparkles::io::RdfFormat::NTriples)
        .unwrap();
    let pattern = QuadPattern {
        graph: GraphMatch::Default,
        ..QuadPattern::any()
    };
    // The union ignores all 10,000 stored default-graph quads. The delta scan
    // polls once per key, so check 5,000 falls inside the second batch, after
    // the first 4,096 keys have been rejected. Batch checks alone cannot reach it.
    const CANCEL_AT: usize = 5_000;
    let mut checks = 0;
    let result = ds.transaction(|tx| {
        remove_matching(tx, &pattern, || {
            checks += 1;
            if checks == CANCEL_AT {
                return Err(EngineError::Cancelled);
            }
            Ok(())
        })
    });
    assert_eq!(checks, CANCEL_AT);
    assert!(matches!(result, Err(EngineError::Cancelled)));
}

#[cfg(test)]
mod history_error_tests {
    use super::*;
    use crate::result_cursor::{SavedJson, SelectCursor, close_cursor_for_wire_error};

    #[test]
    fn busy_timeout_and_cancellation_are_distinct() {
        for (cause, class, retryable) in [
            (EngineError::WriterBusy, "BusyError", true),
            (EngineError::Timeout, "QueryTimeoutError", false),
            (EngineError::Cancelled, "CancelledError", false),
        ] {
            let code = cause.code().to_owned();
            let wire: Value = serde_json::from_str(&err(cause).reason).unwrap();
            assert_eq!(wire["kind"], class);
            assert_eq!(wire["details"]["code"], code);
            assert_eq!(wire["details"]["retryable"], retryable);
        }
    }

    #[test]
    fn gone_history_keeps_node_classification_with_known_or_unresolved_sequence() {
        for seq in [Some(12), None] {
            let error = EngineError::HistoryGone(Box::new(sparkles::history::HistoryGone {
                message: "retained state is gone".into(),
                seq,
                at: seq.is_none().then_some(sparkles::history::At::Time(1_000)),
                head: 57,
                snapshot: None,
                reconstructable: vec![(40, 57)],
                metadata: None,
            }));
            let error = err(error);
            let wire: Value = serde_json::from_str(&error.reason).unwrap();
            assert_eq!(wire["kind"], "NotFoundError");
            assert_eq!(wire["message"], "retained state is gone");
        }
    }

    #[test]
    fn closing_streaming_select_during_term_decode_preserves_final_statistics() {
        let ds = Dataset::memory();
        ds.load_str(
            concat!(
                "<http://e/s> <http://e/p> <http://e/o1> .\n",
                "<http://e/s> <http://e/p> <http://e/o2> .\n",
                "<http://e/s> <http://e/p> <http://e/o3> .\n",
            ),
            sparkles::io::RdfFormat::NTriples,
        )
        .unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let exec = open_query_cursor(
            None,
            &ds,
            "SELECT ?o WHERE { <http://e/s> <http://e/p> ?o }",
            &json!({}),
            cancel.clone(),
            sparkles::sparql::ExecutionMode::Streaming,
        )
        .unwrap();
        let sparkles::sparql::QueryExecution::Select(mut select_cursor) = exec else {
            panic!("expected streaming SELECT cursor");
        };
        // Preload the batch so `pull` enters term decoding without calling `next_batch`.
        let preloaded = select_cursor.next_batch().unwrap().expect("expected batch");
        assert_eq!(preloaded.len(), 3);
        let cursor = Arc::new(Mutex::new(Some(Cursor {
            rows: Rows::Streaming(Box::new(SelectCursor {
                continued: false,
                dictionary: None,
                cursor: *select_cursor,
                batch: Some(preloaded),
                row: 0,
                closed_by_cancel: false,
            })),
            pos: 0,
            returned: None,
        })));
        let statistics: Arc<Mutex<Option<SavedJson>>> = Default::default();
        let close_requested = AtomicBool::new(false);

        // First pull publishes 1 row cleanly (`c.pos == 1`).
        let first = pull(&cursor, &statistics, &None, &close_requested, 1, 65536).unwrap();
        assert!(first.is_some());
        assert_eq!(cursor.lock().as_ref().unwrap().pos, 1);

        // The second pull now checks cancellation when it reserves the wire
        // header, even before it attempts to decode the next term.
        close_requested.store(true, Ordering::Release);
        cancel.store(true, Ordering::Release);

        let res = pull(&cursor, &statistics, &None, &close_requested, 2, 65536);
        assert!(matches!(res, Err(EngineError::Cancelled)));
        assert!(
            cursor.lock().is_some(),
            "decode cancellation must leave cursor intact for close() finalization"
        );
        assert_eq!(
            cursor.lock().as_ref().unwrap().pos,
            1,
            "failed pull must not advance published row count"
        );

        // Also test mid-batch cancellation after 1 row has already been encoded in the
        // failing pull: start at `pos = 4` with a 2-row batch where row 0 has `?b = None`
        // (unbound, skipping `batch.term()`) and row 1 has `?b = <http://e/opt>` (calling
        // `batch.term()` and observing `cancel3`).
        let ds3 = Dataset::memory();
        ds3.load_str(
            "<http://e/s1> <http://e/a> <http://e/v1> .\n<http://e/s2> <http://e/a> <http://e/v2> .\n<http://e/s2> <http://e/b> <http://e/opt> .\n",
            sparkles::io::RdfFormat::NTriples,
        )
        .unwrap();
        let cancel3 = Arc::new(AtomicBool::new(false));
        // Use separate cancellation flags for the preloaded source batch
        // and the receiving cursor. The wire header and unbound row must
        // still be admitted so that cancellation occurs inside batch.term().
        let stream = |flag| {
            let exec = open_query_cursor(
                None,
                &ds3,
                "SELECT ?b WHERE { ?s <http://e/a> ?v OPTIONAL { ?s <http://e/b> ?b } } ORDER BY ?v",
                &json!({}),
                flag,
                sparkles::sparql::ExecutionMode::Streaming,
            )
            .unwrap();
            let sparkles::sparql::QueryExecution::Select(cursor) = exec else {
                panic!("expected streaming SELECT cursor");
            };
            cursor
        };
        let mut source = stream(cancel3.clone());
        let select_cursor3 = stream(Arc::new(AtomicBool::new(false)));
        let preloaded3 = source.next_batch().unwrap().expect("expected 2-row batch");
        assert_eq!(preloaded3.len(), 2);
        // Row 0 has `?b = None` (unbound, skips `batch.term()`), row 1 has `?b = <http://e/opt>`
        // (calls `batch.term()` and observes `cancel3`).
        let cursor3 = Arc::new(Mutex::new(Some(Cursor {
            rows: Rows::Streaming(Box::new(SelectCursor {
                continued: false,
                dictionary: None,
                cursor: *select_cursor3,
                batch: Some(preloaded3),
                row: 0,
                closed_by_cancel: false,
            })),
            pos: 4,
            returned: None,
        })));
        cancel3.store(true, Ordering::Release);
        let res3 = pull(&cursor3, &statistics, &None, &close_requested, 2, 65536);
        assert!(matches!(res3, Err(EngineError::Cancelled)));
        let mut taken3 = cursor3.lock().take().expect("cursor still present");
        let Rows::Streaming(state3) = &mut taken3.rows else {
            unreachable!();
        };
        assert_eq!(
            state3.row, 1,
            "row 0 was encoded into the discarded in-flight batch before row 1 cancelled"
        );
        state3.cursor.close();
        let final_json3 = state3.save_stats(taken3.pos, true).unwrap()();
        let parsed3: Value = serde_json::from_str(&final_json3).unwrap();
        assert_eq!(parsed3["stats"]["status"], "stopped");
        assert_eq!(
            parsed3["sentRows"], 4,
            "discarded row from cancelled in-flight batch must not be counted in sentRows"
        );

        // Finalize the first cursor too and verify its exact sentRows (1) and status.
        let mut taken = cursor.lock().take().expect("cursor still present");
        let Rows::Streaming(state) = &mut taken.rows else {
            unreachable!();
        };
        state.cursor.close();
        let final_json = state.save_stats(taken.pos, true).unwrap()();
        let parsed: Value = serde_json::from_str(&final_json).unwrap();
        assert_eq!(parsed["stats"]["status"], "stopped");
        assert_eq!(parsed["sentRows"], 1);
    }

    #[test]
    fn wire_error_on_streaming_select_records_final_statistics_and_closes_cursor() {
        let ds = Dataset::memory();
        ds.load_str(
            "<http://e/s> <http://e/p> <http://e/o1> .\n<http://e/s> <http://e/p> <http://e/o2> .\n",
            sparkles::io::RdfFormat::NTriples,
        )
        .unwrap();
        let exec = open_query_cursor(
            None,
            &ds,
            "SELECT ?o WHERE { <http://e/s> <http://e/p> ?o }",
            &json!({}),
            Arc::new(AtomicBool::new(false)),
            sparkles::sparql::ExecutionMode::Streaming,
        )
        .unwrap();
        let sparkles::sparql::QueryExecution::Select(mut select_cursor) = exec else {
            panic!("expected streaming SELECT cursor");
        };
        // Pull the final batch so the core cursor reaches `Complete` while rows remain
        // buffered in `SelectCursor::batch` (where `closing = false` would report `open`).
        let buffered = select_cursor.next_batch().unwrap().expect("expected batch");
        assert_eq!(buffered.len(), 2);
        assert_eq!(
            select_cursor.stats().status,
            sparkles::sparql::CursorStatus::Complete
        );
        let mut lock = Some(Cursor {
            rows: Rows::Streaming(Box::new(SelectCursor {
                continued: false,
                dictionary: None,
                cursor: *select_cursor,
                batch: Some(buffered),
                row: 0,
                closed_by_cancel: false,
            })),
            pos: 2,
            returned: None,
        });
        let statistics: Mutex<Option<SavedJson>> = Default::default();
        let error = EngineError::invalid("wire batch text exceeds u32 UTF-16 offset limit");
        close_cursor_for_wire_error(&mut lock, &statistics, &error);
        assert!(lock.is_none());
        let saved = statistics
            .lock()
            .as_ref()
            .expect("final statistics must be recorded on wire error")();
        let parsed: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(parsed["stats"]["status"], "failed");
        assert_eq!(parsed["stats"]["error"], error.to_string());
        assert_eq!(parsed["sentRows"], 2);
    }
}

#[cfg(all(test, feature = "reasoning"))]
mod inference_tests {
    use super::*;

    #[test]
    fn sparse_query_and_explain_options_use_the_current_setting() {
        let ds = Dataset::memory();
        ds.set_query_reasoning(Some(
            inference::setting(json!({
                "default":"demand", "profile":"rdfs", "budget":{"maxDerived":17,"maxUnion":42}
            }))
            .unwrap(),
        ))
        .unwrap();
        let resolve = |v: Value| resolved_read_options(&ds, &v, Arc::default(), false, None);
        let (opts, effective) =
            resolve(json!({"at":"commit:0","inference":{"profile":"owl-ql"}})).unwrap();
        let effective = json!(effective);
        assert!(opts.reasoning.is_some());
        assert_eq!(effective["mode"], "demand");
        assert_eq!(effective["profile"], "owl-ql");
        assert_eq!(effective["maxDerived"], 17);
        assert_eq!(effective["maxUnion"], 42);
        let (off, _) = resolve(json!({"inference":{"mode":"off"}})).unwrap();
        assert!(
            off.reasoning.is_none() && off.rdfs.is_none() && off.default_graph_extra.is_empty()
        );
        for v in [
            json!({"inference":{"mode":"classify"}}),
            json!({"inference":{"maxDerived":0}}),
            // JSON.stringify turns both NaN and infinity into null.
            json!({"inference":{"maxDerived":null}}),
            json!({"inference":{"maxDerived":1.25}}),
            json!({"inference":{"maxDerived":1u64 << 53}}),
            json!({"inference":{"max_derived":null}}),
            json!({"inference":{"mode":"off","profile":"owl-ql"}}),
            json!({"includeInferred":false,"inference":{"mode":"auto"}}),
        ] {
            assert!(resolve(v).is_err());
        }
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[tokio::test]
    async fn queued_and_expired_requests_cannot_take_permits() {
        let s = Arc::new(Semaphore::new(0));
        let flag = AtomicBool::new(false);
        let v = json!({"timeout": 5});
        let deadline = operation_deadline(&v).unwrap();
        let failure = permit_until(s.clone(), &v, &flag, deadline, || false)
            .await
            .unwrap_err();
        assert!(failure.reason.contains("QueryTimeoutError"));
        s.add_permits(1);
        assert!(
            permit_until(s.clone(), &v, &flag, deadline, || false)
                .await
                .is_err()
        );
        assert_eq!(s.available_permits(), 1);
        assert!(matches!(
            query_options(&v, Arc::default(), deadline),
            Err(EngineError::Timeout)
        ));
    }

    #[test]
    fn resuming_a_cursor_pauses_only_the_consumers_time() {
        use std::sync::atomic::AtomicU64;
        let pause = AtomicU64::new(0);
        let now = Instant::now();
        let expired = now - Duration::from_secs(5);
        let resumed =
            resume_deadline(Some(expired), &pause, Some(now - Duration::from_secs(2))).unwrap();
        assert!(resumed >= expired + Duration::from_secs(2));
        assert!(resumed < Instant::now());
        assert_eq!(resume_deadline(Some(expired), &pause, None), Some(resumed));
    }

    #[test]
    fn query_limits_are_checked_before_conversion() {
        for n in [
            json!(0),
            json!(-1),
            json!(0.25),
            json!(null),
            json!(1_u64 << 53),
        ] {
            assert!(query_options(&json!({"maxRows": n}), Arc::default(), None).is_err());
            assert!(operation_deadline(&json!({"timeout": n})).is_err());
        }
        let v = json!({"timeout": 1000, "maxMemoryBytes": 1024});
        let deadline = operation_deadline(&v).unwrap();
        let opts = query_options(&v, Arc::default(), deadline).unwrap();
        assert_eq!(opts.deadline, deadline);
        assert_eq!(opts.write.deadline, deadline);
        assert_eq!(opts.timeout, None);
        assert_eq!(opts.max_rows, None);
        assert_eq!(opts.max_memory_bytes, Some(1024));
    }

    #[test]
    fn canonical_error_categories_fix_node_fallthroughs() {
        let kind_of = |e: EngineError| -> String {
            let v: Value = serde_json::from_str(err(e).reason.as_str()).unwrap();
            v["kind"].as_str().unwrap().to_string()
        };
        assert_eq!(
            kind_of(EngineError::HistoryUnsupported("no history".into())),
            "UnsupportedError"
        );
        assert_eq!(
            kind_of(EngineError::TextUnavailable("stale".into())),
            "UnsupportedError"
        );
        let make_patch = |kind| {
            EngineError::Patch(Box::new(sparkles::patch::PatchError {
                kind,
                message: "bad".into(),
                row: None,
                line: Some(1),
                column: None,
                offset: None,
                mismatch: None,
            }))
        };
        assert_eq!(
            kind_of(make_patch(sparkles::patch::PatchErrorKind::Syntax)),
            "RdfSyntaxError"
        );
        assert_eq!(
            kind_of(make_patch(sparkles::patch::PatchErrorKind::Term)),
            "InvalidInputError"
        );
        assert_eq!(
            kind_of(make_patch(sparkles::patch::PatchErrorKind::PrevMismatch)),
            "ConflictError"
        );
        assert_eq!(kind_of(EngineError::WriterBusy), "BusyError");
    }

    #[test]
    fn windows_verbatim_prefixes_strip_cleanly_and_file_urls_are_valid_iris() {
        let exact_247 = format!(r"\\?\C:\{}", "a".repeat(244));
        let exact_248 = format!(r"\\?\C:\{}", "a".repeat(245));
        let utf16_248 = format!("\\\\?\\C:\\{}\u{1F600}", "a".repeat(243));
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\C:\Users\runneradmin\AppData\Local\Temp\db"),
            r"C:\Users\runneradmin\AppData\Local\Temp\db"
        );
        assert_eq!(strip_verbatim_prefix_str(r"\\?\C:\"), r"C:\");
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\UNC\server\share\dir\db"),
            r"\\server\share\dir\db"
        );
        assert_eq!(strip_verbatim_prefix_str(&exact_247), &exact_247[4..]);
        for preserved in [
            r"\\?\C:\data\db.",
            r"\\?\C:\data\db ",
            r"\\?\C:\data\NUL.ttl",
            r"\\?\C:\data\con",
            r"\\?\C:\data\COM9.txt",
            r"\\?\C:\data\COM¹",
            r"\\?\C:\data\com¹ .ttl",
            r"\\?\C:\data\lpt².ttl",
            r"\\?\C:\data\LPT³.ttl",
            r"\\?\C:\data\lpt1",
            r"\\?\C:\data\NUL .ttl",
            r"\\?\C:\data\.\db",
            r"\\?\C:\data\..\db",
            r"\\?\C:\data/db",
            r"\\?\C:\data\\db",
            r"\\?\UNC\server\share\dir.",
            r"\\?\UNC\server\share\NUL",
            r"\\?\UNC\server",
            r"\\?\Volume{1234}\db",
            "/private/var/folders/db",
            exact_248.as_str(),
            utf16_248.as_str(),
        ] {
            assert_eq!(
                strip_verbatim_prefix_str(preserved),
                preserved,
                "expected preserved: {preserved}"
            );
        }

        let cases = [
            (
                r"\\?\C:\Users\runneradmin\AppData\Local\Temp\sparkles-syntaxes-OMQYFU\d.trix",
                "file:///C:/Users/runneradmin/AppData/Local/Temp/sparkles-syntaxes-OMQYFU/d.trix",
            ),
            (r"\\?\C:\data\db.\d.trix", "file:///C:/data/db./d.trix"),
            (r"\\?\C:\data\db ", "file:///C:/data/db%20"),
            (
                r"C:\Users\with space\d.trix",
                "file:///C:/Users/with%20space/d.trix",
            ),
            (
                r"\\?\UNC\server\share\my dir\d.trix",
                "file://server/share/my%20dir/d.trix",
            ),
            (
                r"\\?\UNC\server\share\dir.\d.trix",
                "file://server/share/dir./d.trix",
            ),
            (
                "/tmp/sparkles syntaxes/a#b/d.trix",
                "file:///tmp/sparkles%20syntaxes/a%23b/d.trix",
            ),
            ("/tmp/100% done.ttl", "file:///tmp/100%25%20done.ttl"),
            (r"/tmp/a\b.ttl", "file:///tmp/a%5Cb.ttl"),
        ];
        for (input, expected) in cases {
            let url =
                file_url_from_str(input).unwrap_or_else(|| panic!("expected file URL for {input}"));
            assert_eq!(url, expected, "input={input}");
            oxrdf::NamedNode::new(&url).unwrap_or_else(|e| panic!("invalid IRI {url}: {e}"));
        }

        for rejected in [
            "",
            "data/input.ttl",
            "./input.ttl",
            "../input.ttl",
            "C:input.ttl",
            r"\\",
            r"\\server",
            r"\\?\UNC\server",
            r"\\.\PhysicalDrive0",
            r"\\.\pipe\sparkles",
            r"\\./PhysicalDrive0",
            r"\\?\Volume{1234}\db",
            r"\\?\pipe\sparkles",
        ] {
            assert_eq!(
                file_url_from_str(rejected),
                None,
                "expected rejection for {rejected}"
            );
        }

        let rel_url = file_url_from_path(Path::new("data/input.ttl"))
            .expect("relative path should resolve against current_dir");
        let rel_rest = rel_url
            .strip_prefix("file://")
            .unwrap_or_else(|| panic!("expected file:// prefix, got {rel_url}"));
        let rel_prefix = rel_rest
            .strip_suffix("/data/input.ttl")
            .unwrap_or_else(|| panic!("expected /data/input.ttl suffix, got {rel_url}"));
        let is_local = rel_rest.starts_with('/');
        let is_unc = rel_prefix.split_once('/').is_some_and(|(host, rest)| {
            !host.is_empty() && !rest.split('/').next().unwrap_or("").is_empty()
        });
        assert!(is_local || is_unc, "got {rel_url}");
        oxrdf::NamedNode::new(&rel_url).expect("absolutized relative path must be a valid IRI");

        for (base_path, expected_resolved) in [
            ("/tmp/dir/a.ttl", "file:///tmp/dir/sub.ttl"),
            (r"C:\tmp\dir\a.ttl", "file:///C:/tmp/dir/sub.ttl"),
            (r"/tmp/100%/a\b.ttl", "file:///tmp/100%25/sub.ttl"),
        ] {
            let base = file_url_from_str(base_path).expect("valid base file URL");
            let mut quads = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::Turtle)
                .with_base_iri(&base)
                .expect("base IRI must parse")
                .for_slice(b"<sub.ttl> <urn:p> <urn:o> .");
            let quad = quads
                .next()
                .expect("expected one quad")
                .expect("valid turtle");
            assert_eq!(
                quad.subject,
                oxrdf::NamedOrBlankNode::NamedNode(
                    oxrdf::NamedNode::new(expected_resolved).unwrap()
                )
            );
        }
    }
}
