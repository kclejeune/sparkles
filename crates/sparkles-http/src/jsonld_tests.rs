use super::*;

fn direct(limit: u64) -> Direct {
    Direct {
        request: RequestForm {
            selection: Selection {
                mode: Mode::Expanded,
                context: None,
                frame: None,
                explicit: true,
            },
            limits: ResponseLimits {
                memory_bytes: Some(limit),
                result_bytes: None,
                timeout: Duration::from_secs(10),
            },
            loader: Arc::new(jsonld::MapLoader::new()),
            result: Default::default(),
            cancel: Default::default(),
        },
        memory: MemoryCharge::new(None, Some(limit)),
    }
}

#[test]
fn cursor_batches_share_credit_and_refusal_stops_the_producer() {
    use sparkles::sparql::{CursorOptions, graph_cursor, pool::QueryPool};
    use sparkles::store::Store;

    const LIMIT: u64 = 4 << 20;
    let store = Store::in_memory(Default::default());
    let pool = QueryPool::new(16 << 20);
    for refuse in [false, true] {
        let grant = Arc::new(pool.empty_grant());
        let opts = QueryOptions {
            max_memory_bytes: Some(LIMIT),
            grant: Some(grant.clone()),
            ..Default::default()
        };
        let mut cursor = graph_cursor(
            store.snapshot(),
            "CONSTRUCT { ?s <urn:p> ?s } WHERE { VALUES ?s { <urn:a> <urn:b> <urn:c> } }",
            &opts,
            &CursorOptions::new().with_batch_rows(1),
        )
        .unwrap();
        let budget = cursor.output_budget();
        let mut direct = direct(LIMIT);
        direct.memory = MemoryCharge::new(Some(grant.clone()), Some(LIMIT));
        let result = direct.request.result.clone();
        let mut batches = 0;
        direct
            .run(
                cursor.cancellation_token(),
                cursor.deadline(),
                None,
                Some(budget.clone()),
                |push| {
                    while let Some(batch) = cursor.next_batch()? {
                        batches += 1;
                        let before = budget.live_bytes();
                        for quad in batch.quads() {
                            if refuse && batches == 2 {
                                // A later cursor allocation leaves too little room for
                                // the reader to copy this literal into its node map.
                                let _other = budget.reserve(budget.room() - 1024)?;
                                let mut large = quad.clone();
                                large.object =
                                    oxrdf::Literal::new_simple_literal("x".repeat(128 << 10))
                                        .into();
                                push(&large)?;
                            } else {
                                push(quad)?;
                            }
                        }
                        if batches == 1 {
                            assert!(budget.live_bytes() >= before + (64 << 10));
                            // The cursor cannot spend the reader's credit again.
                            assert!(matches!(
                                budget.reserve(LIMIT - before),
                                Err(Error::BudgetExceeded(_))
                            ));
                        }
                    }
                    Ok(())
                },
            )
            .unwrap();
        assert!(budget.peak_bytes() <= LIMIT);
        drop(cursor);
        drop(budget);
        let answer = result.lock().take().unwrap();
        if refuse {
            assert_eq!(batches, 2);
            let error = answer.err().unwrap();
            assert_eq!(error.status(), StatusCode::INSUFFICIENT_STORAGE);
            assert_eq!(error.1["budget"], "memory");
        } else {
            assert_eq!(batches, 3);
            let converted = answer.unwrap_or_else(|e| panic!("{}", e.1));
            let retained = jsonld::estimated_size(&converted.document);
            // The cursor ledger reserves pool credit in steps. Only the
            // document lease counts as live workspace during encoding.
            assert_eq!(converted.credit.as_ref().unwrap().bytes(), retained);
            assert!(grant.used() >= retained);
            assert_eq!(
                converted.memory.engine_budget().unwrap(),
                Some(LIMIT - retained)
            );
            drop(converted);
        }
        assert_eq!(grant.used(), 0);
    }
}

#[test]
fn query_deadline_ends_production_but_conversion_gets_its_own_timeout() {
    // Context loading happens only after the producer finishes. Cross the
    // query deadline there and do enough work to poll the conversion clock.
    struct LateContext(Instant);
    impl ContextLoader for LateContext {
        fn load(&self, iri: &str) -> Result<jsonld::RemoteDocument, jsonld::LoadError> {
            std::thread::sleep(self.0.saturating_duration_since(Instant::now()));
            let terms: serde_json::Map<_, _> = (0..512)
                .map(|i| (format!("t{i}"), J::from(format!("urn:t{i}"))))
                .collect();
            Ok(jsonld::RemoteDocument {
                document_url: iri.into(),
                document: Arc::new(serde_json::json!({"@context": terms})),
            })
        }
    }

    let timeout = Duration::from_millis(400);
    for empty in [false, true] {
        let mut form = direct(8 << 20);
        form.request.limits.timeout = timeout;
        form.request.selection.mode = Mode::Compacted;
        form.request.selection.context = Some(Arc::new(J::from("http://example.org/context")));
        let deadline = Instant::now() + timeout;
        let loaded = deadline + timeout / 4;
        form.request.loader =
            Arc::new(jsonld::MapLoader::new().with_fallback(Arc::new(LateContext(loaded))));
        let result = form.request.result.clone();
        form.run(Default::default(), Some(deadline), None, None, |push| {
            // The first batch uses half the query timeout. Conversion
            // needs three quarters of the same timeout after that.
            std::thread::sleep(timeout / 2);
            if !empty {
                push(&oxrdf::Quad::new(
                    oxrdf::NamedNode::new("urn:s").unwrap(),
                    oxrdf::NamedNode::new("urn:p").unwrap(),
                    oxrdf::Literal::new_simple_literal("x"),
                    oxrdf::GraphName::DefaultGraph,
                ))?;
            }
            Ok(())
        })
        .unwrap();
        result
            .lock()
            .take()
            .unwrap()
            .unwrap_or_else(|e| panic!("empty={empty} {}", e.1));
        assert!(Instant::now() >= loaded);
        assert!(matches!(
            direct(8 << 20).run(Default::default(), Some(deadline), None, None, |_| Ok(())),
            Err(Error::Timeout)
        ));
    }
}

#[test]
fn direct_conversion_observes_cancellation_and_aggregate_memory() {
    let input = oxrdf::Quad::new(
        oxrdf::NamedNode::new("urn:s").unwrap(),
        oxrdf::NamedNode::new("urn:p").unwrap(),
        oxrdf::Literal::new_simple_literal("x"),
        oxrdf::GraphName::DefaultGraph,
    );
    for (cancelled, limit, status) in [
        (true, 1 << 20, StatusCode::SERVICE_UNAVAILABLE),
        (false, 1, StatusCode::INSUFFICIENT_STORAGE),
    ] {
        let direct = direct(limit);
        let result = direct.request.result.clone();
        let cancel = Arc::new(AtomicBool::new(cancelled));
        let mut scanned = 0;
        direct
            .run(cancel, None, None, None, |push| {
                for _ in 0..100 {
                    scanned += 1;
                    push(&input)?;
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(scanned, 1);
        let error = result.lock().take().unwrap().err().unwrap();
        assert_eq!(error.status(), status);
        if cancelled {
            assert_eq!(error.1["code"], "cancelled");
        } else {
            assert_eq!(error.1["budget"], "memory");
        }
    }
}

#[test]
fn a_registered_document_is_charged_before_it_is_copied() {
    let document = Arc::new(serde_json::json!({"@context": {"t": "x".repeat(1000)}}));
    let form = |mode: Mode, budget: u64| {
        let shared = Some(document.clone());
        let (context, frame) = match mode {
            Mode::Framed => (None, shared),
            _ => (shared, None),
        };
        let selection = Selection {
            mode,
            context,
            frame,
            explicit: true,
        };
        let options = Options {
            memory: Some(Arc::new(move |bytes| bytes <= budget)),
            ..Options::default()
        };
        selection.form(Vec::new(), &options)
    };
    for mode in [Mode::Compacted, Mode::Flattened, Mode::Framed] {
        assert!(matches!(form(mode, 1000), Err(JsonLdError::Limit { .. })));
        assert!(form(mode, 1 << 20).is_ok());
    }
    assert_eq!(Arc::strong_count(&document), 1);
}

fn accept(value: &str) -> Option<Mode> {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT, HeaderValue::from_str(value).unwrap());
    accepted(&headers)
}

#[test]
fn the_best_json_ld_range_names_the_form() {
    let profile =
        |form: &str| format!("application/ld+json;profile=\"http://www.w3.org/ns/json-ld#{form}\"");
    assert_eq!(accept(&profile("compacted")), Some(Mode::Compacted));
    assert_eq!(accept(&profile("expanded")), Some(Mode::Expanded));
    assert_eq!(accept(&profile("framed")), Some(Mode::Framed));
    assert_eq!(accept(&profile("streaming")), None);
    assert_eq!(accept("application/ld+json"), None);
    assert_eq!(accept("text/turtle, */*"), None);
    assert_eq!(
        accept(&profile("flattened http://www.w3.org/ns/json-ld#compacted")),
        Some(Mode::FlattenedCompacted)
    );
    // a plain range that the client prefers leaves the document as it is
    assert_eq!(
        accept(&format!(
            "application/ld+json, {};q=0.5",
            profile("expanded")
        )),
        None
    );
    assert_eq!(
        accept(&format!(
            "application/ld+json;q=0.2, {};q=0.5",
            profile("expanded")
        )),
        Some(Mode::Expanded)
    );
    assert_eq!(accept(&format!("{};q=0", profile("expanded"))), None);
}
