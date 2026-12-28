use super::*;
use oxrdf::{BlankNode, GraphName, Literal, NamedNode, Term, Triple};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

fn options() -> Options {
    Options::default()
}

fn expanded(input: Value) -> Value {
    expand(&input, &options()).unwrap()
}

/// Compact without the `@context` entry of the result.
fn compacted(input: Value, context: Value) -> Value {
    let mut result = compact(&input, &context, &options()).unwrap();
    result.as_object_mut().unwrap().remove("@context");
    result
}

fn framed(input: Value, frame_: Value) -> Value {
    let mut result = frame(&input, &frame_, &options()).unwrap();
    result.as_object_mut().unwrap().remove("@context");
    result
}

#[track_caller]
fn expand_fails(input: Value, code: ErrorCode) {
    let error = expand(&input, &options()).unwrap_err();
    assert_eq!(error.code(), Some(code), "{error}");
}

fn iri(s: &str) -> NamedNode {
    NamedNode::new(s).unwrap()
}

fn quad(s: &str, p: &str, o: impl Into<Term>) -> Quad {
    let subject: NamedOrBlankNode = match s.strip_prefix("_:") {
        Some(b) => BlankNode::new(b).unwrap().into(),
        None => iri(s).into(),
    };
    Quad::new(subject, iri(p), o, GraphName::DefaultGraph)
}

fn blank(s: &str) -> BlankNode {
    BlankNode::new(s).unwrap()
}

fn lines(quads: &[Quad]) -> BTreeSet<String> {
    quads.iter().map(ToString::to_string).collect()
}

mod contexts {
    use super::*;

    #[test]
    fn vocab_base_language_and_direction_apply() {
        let result = expanded(json!({
            "@context": {
                "@vocab": "http://v.test/", "@base": "http://b.test/dir/",
                "@language": "en", "@direction": "ltr",
                "plain": {"@language": null, "@direction": null}
            },
            "@id": "../x", "@type": "T", "name": "n", "plain": "p"
        }));
        assert_eq!(
            result,
            json!([{
                "@id": "http://b.test/x",
                "@type": ["http://v.test/T"],
                "http://v.test/name": [{"@value": "n", "@language": "en", "@direction": "ltr"}],
                "http://v.test/plain": [{"@value": "p"}]
            }])
        );
    }

    #[test]
    fn terms_can_refer_to_terms_defined_later() {
        let result = expanded(json!({
            "@context": {"a": "z:a", "z": "http://z.test/"},
            "a": 1
        }));
        assert_eq!(result, json!([{"http://z.test/a": [{"@value": 1}]}]));
    }

    #[test]
    fn cyclic_definitions_fail() {
        expand_fails(
            json!({"@context": {"a": "b:x", "b": "a:y"}, "a": 1}),
            ErrorCode::CyclicIriMapping,
        );
    }

    #[test]
    fn protected_terms_cannot_change() {
        let protected = json!({"@protected": true, "a": "http://a.test/"});
        expand_fails(
            json!({"@context": [protected, {"a": "http://b.test/"}], "a": 1}),
            ErrorCode::ProtectedTermRedefinition,
        );
        expand_fails(
            json!({"@context": [protected, null], "a": 1}),
            ErrorCode::InvalidContextNullification,
        );
        // the same definition is no change
        expanded(json!({"@context": [protected, {"a": "http://a.test/"}], "a": 1}));
        // a property-scoped context may change it
        let result = expanded(json!({
            "@context": {
                "@protected": true,
                "a": "http://a.test/",
                "p": {"@id": "http://p.test/", "@context": {"a": "http://c.test/"}}
            },
            "p": {"a": 1}
        }));
        assert_eq!(
            result,
            json!([{"http://p.test/": [{"http://c.test/": [{"@value": 1}]}]}])
        );
    }

    #[test]
    fn type_scoped_contexts_stop_at_nested_nodes_unless_they_propagate() {
        let document = |propagate: Value| {
            json!({
                "@context": {
                    "@vocab": "http://v.test/",
                    "T": {"@context": {"@propagate": propagate, "x": "http://scoped.test/x"}}
                },
                "@type": "T", "x": 1, "p": {"x": 2}
            })
        };
        assert_eq!(
            expanded(document(json!(false)))[0]["http://v.test/p"],
            json!([{"http://v.test/x": [{"@value": 2}]}])
        );
        assert_eq!(
            expanded(document(json!(true)))[0]["http://v.test/p"],
            json!([{"http://scoped.test/x": [{"@value": 2}]}])
        );
    }

    #[test]
    fn version_must_be_1_1() {
        expand_fails(
            json!({"@context": {"@version": 1.0}}),
            ErrorCode::InvalidVersionValue,
        );
    }

    #[test]
    fn imports_merge_below_the_importing_context() {
        let mut loader = MapLoader::new();
        loader.insert(
            "http://c.test/base",
            json!({"@context": {"a": "http://a.test/", "b": "http://b.test/"}}),
        );
        let options = Options {
            loader: Arc::new(loader),
            ..options()
        };
        let input = json!({
            "@context": {"@import": "http://c.test/base", "b": "http://own.test/"},
            "a": 1, "b": 2
        });
        assert_eq!(
            expand(&input, &options).unwrap(),
            json!([{"http://a.test/": [{"@value": 1}], "http://own.test/": [{"@value": 2}]}])
        );
    }

    #[test]
    fn the_url_of_a_context_loses_its_dot_segments() {
        let mut loader = MapLoader::new();
        loader.insert(
            "https://c.test/context",
            json!({"@context": {"a": "http://a.test/"}}),
        );
        let options = Options {
            loader: Arc::new(loader),
            base: Some("http://b.test/dir/doc".into()),
            ..options()
        };
        let url = "https://c.test/a/../context";
        for context in [json!(url), json!({"@import": url})] {
            // an identifier with a scheme stays as it is
            let input = json!({"@context": context, "@id": "http://i.test/x/../y", "a": 1});
            assert_eq!(
                expand(&input, &options).unwrap(),
                json!([{"@id": "http://i.test/x/../y", "http://a.test/": [{"@value": 1}]}])
            );
        }
    }

    #[test]
    fn keywords_cannot_be_defined() {
        expand_fails(
            json!({"@context": {"@id": "http://a.test/"}}),
            ErrorCode::KeywordRedefinition,
        );
        expand_fails(
            json!({"@context": {"a": {"@id": "http://a.test/", "@container": ["@list", "@set"]}}}),
            ErrorCode::InvalidContainerMapping,
        );
    }
}

mod security {
    use super::*;

    #[test]
    fn no_remote_context_loads_by_default() {
        let input = json!({"@context": "https://schema.org/", "name": "x"});
        let error = expand(&input, &options()).unwrap_err();
        assert!(matches!(error, JsonLdError::Load { .. }), "{error}");
        assert_eq!(error.code(), Some(ErrorCode::LoadingRemoteContextFailed));
    }

    #[test]
    fn contexts_that_load_each_other_end_at_the_limit() {
        let mut loader = MapLoader::new();
        loader
            .insert("http://c.test/1", json!({"@context": "http://c.test/2"}))
            .insert("http://c.test/2", json!({"@context": "http://c.test/1"}));
        let options = Options {
            loader: Arc::new(loader),
            ..options()
        };
        let error = expand(&json!({"@context": "http://c.test/1"}), &options).unwrap_err();
        assert_eq!(error.code(), Some(ErrorCode::ContextOverflow));
    }

    #[test]
    fn the_limit_counts_different_remote_contexts() {
        let mut loader = MapLoader::new();
        let iris: Vec<String> = (0..4).map(|i| format!("http://c.test/{i}")).collect();
        for iri in &iris {
            loader.insert(iri.as_str(), json!({"@context": {}}));
        }
        let mut options = Options {
            loader: Arc::new(loader),
            ..options()
        };
        options.limits.max_remote_contexts = 3;
        // side by side, where no context loads another, and one of them twice
        expand(
            &json!({"@context": [iris[0], iris[1], iris[2], iris[0]]}),
            &options,
        )
        .unwrap();
        let import = json!({"@context": [iris[0], iris[1], iris[2], {"@import": iris[3]}]});
        for input in [json!({"@context": iris}), import] {
            let error = expand(&input, &options).unwrap_err();
            assert_eq!(error.code(), Some(ErrorCode::ContextOverflow), "{input}");
        }
    }

    #[test]
    fn origins_match_whole() {
        let mut policy = RemotePolicy::default();
        assert!(!policy.permits("https://example.org/c"));
        policy.allow_origin("https://example.org").unwrap();
        assert!(policy.permits("https://example.org/c"));
        assert!(policy.permits("https://EXAMPLE.org:443/c"));
        for refused in [
            "http://example.org/c",
            "https://example.org.evil.test/c",
            "https://example.org@evil.test/c",
            "https://example.org:8443/c",
            "file:///etc/passwd",
            "//example.org/c",
        ] {
            assert!(!policy.permits(refused), "{refused}");
        }
        for invalid in ["https://example.org/path", "file:///", "example.org"] {
            assert!(policy.allow_origin(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn redirects_out_of_the_policy_are_refused() {
        let mut policy = RemotePolicy::default();
        policy.allow_origin("https://example.org").unwrap();
        let loader = PolicyLoader::new(policy, |_: &str| {
            Ok(RemoteDocument {
                document_url: "http://169.254.169.254/latest".into(),
                document: Arc::new(json!({"@context": {}})),
            })
        });
        assert!(loader.load("https://example.org/c").is_err());
    }

    #[test]
    fn private_addresses_are_not_public() {
        for private in [
            "127.0.0.1",
            "10.1.2.3",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "::ffff:10.0.0.1",
            "fe80::1",
            "fd00::1",
            "2002:0a00:0001::",
        ] {
            let address = private.parse().unwrap();
            assert!(!RemotePolicy::is_public_address(address), "{private}");
        }
        for public in ["93.184.216.34", "2606:4700::1111"] {
            assert!(
                RemotePolicy::is_public_address(public.parse().unwrap()),
                "{public}"
            );
        }
    }

    fn nested(depth: usize) -> Value {
        (0..depth).fold(
            json!({"http://p.test/": 1}),
            |v, _| json!({"http://p.test/": v}),
        )
    }

    #[test]
    fn depth_steps_and_bytes_are_bounded() {
        let error = expand(&nested(600), &options()).unwrap_err();
        assert!(matches!(error, JsonLdError::Limit { .. }), "{error}");
        expand(&nested(200), &options()).unwrap();
        for limits in [
            Limits {
                max_steps: 20,
                ..Limits::default()
            },
            Limits {
                max_bytes: 500,
                ..Limits::default()
            },
        ] {
            let options = Options {
                limits,
                ..options()
            };
            let error = expand(&nested(50), &options).unwrap_err();
            assert!(matches!(error, JsonLdError::Limit { .. }), "{error}");
        }
    }

    fn is_limit<T: std::fmt::Debug>(result: Result<T>) -> bool {
        matches!(result, Err(JsonLdError::Limit { .. }))
    }

    #[test]
    fn one_long_literal_counts_before_it_is_copied() {
        let text = "x".repeat(100_000);
        let mut options = options();
        options.limits.max_bytes = 50_000;
        let property = json!({"http://p.test/": text});
        assert!(is_limit(expand(&property, &options)));
        for value in [
            json!({"@value": text}),
            json!({"@value": "a", "@type": format!("http://t.test/{text}")}),
            json!({"@value": {"a": [text]}, "@type": "@json"}),
            json!({"@id": format!("http://i.test/{text}")}),
        ] {
            let input = json!([{"@id": "http://a.test/", "http://p.test/": [value]}]);
            assert!(is_limit(expand(&input, &options)));
            assert!(is_limit(to_rdf(&input, &options)));
        }
        let json = NamedNode::new(format!("{RDF}JSON")).unwrap();
        for literal in [
            Literal::from(text.as_str()),
            Literal::new_typed_literal(format!("[\"{text}\"]"), json.clone()),
            // short, and far larger once it is parsed
            Literal::new_typed_literal(format!("[{}{{}}]", "{},".repeat(1000)), json),
        ] {
            let quads = [quad("http://a.test/", "http://p.test/", literal)];
            assert!(is_limit(from_rdf(&quads, &options)));
        }
    }

    #[test]
    fn a_memory_check_is_asked_for_no_more_than_is_left() {
        let input = json!([{"http://p.test/": [{"@value": "a"}]}]);
        let run = |budget: u64| {
            let left = std::sync::Mutex::new(budget);
            let options = Options {
                memory: Some(Arc::new(move |n| {
                    let mut left = left.lock().unwrap();
                    let enough = n <= *left;
                    if enough {
                        *left -= n;
                    }
                    enough
                })),
                ..options()
            };
            expand(&input, &options)
        };
        assert!(run(1 << 20).is_ok());
        // less than a whole batch, and still enough
        assert!(run(20_000).is_ok());
        assert!(is_limit(run(100)));
    }

    #[test]
    fn json_literals_and_other_values_keep_to_the_depth() {
        let deep = |n: usize| (0..n).fold(json!(1), |v, _| json!([v]));
        let mut options = options();
        options.limits.max_depth = 50;
        let literal = |n| json!([{"http://p.test/": [{"@value": deep(n), "@type": "@json"}]}]);
        expand(&literal(20), &options).unwrap();
        assert!(is_limit(expand(&literal(60), &options)));
        // an entry that is invalid, and that the error would print
        assert!(is_limit(expand(&json!({"@id": deep(60)}), &options)));
        assert!(is_limit(compact(&json!([]), &deep(60), &options)));
        assert!(is_limit(frame(
            &json!([]),
            &json!({"p": deep(60)}),
            &options
        )));
        let json = NamedNode::new(format!("{RDF}JSON")).unwrap();
        let text = deep(60).to_string();
        let quads = [quad(
            "http://a.test/",
            "http://p.test/",
            Literal::new_typed_literal(text, json),
        )];
        assert!(is_limit(from_rdf(&quads, &options)));
    }

    #[test]
    fn the_depth_counts_everything_around_a_json_literal() {
        let json = NamedNode::new(format!("{RDF}JSON")).unwrap();
        // six arrays
        let literal = Literal::new_typed_literal("[[[[[[1]]]]]]", json);
        let list = |graph: GraphName| {
            [
                quad("http://a.test/", "http://p.test/", blank("l")),
                quad("_:l", &format!("{RDF}first"), literal.clone()),
                quad("_:l", &format!("{RDF}rest"), iri(&format!("{RDF}nil"))),
            ]
            .map(|q| Quad {
                graph_name: graph.clone(),
                ..q
            })
            .to_vec()
        };
        let named = GraphName::NamedNode(NamedNode::new("http://g.test/").unwrap());
        let alone = vec![quad("http://a.test/", "http://p.test/", literal.clone())];
        for (quads, depth) in [
            (alone, 10),
            (list(GraphName::DefaultGraph), 12),
            (list(named), 14),
        ] {
            let mut options = options();
            options.limits.max_depth = depth;
            let value = from_rdf(&quads, &options).unwrap();
            let nested = Processor::new(&options).containers(&value).unwrap();
            assert_eq!(nested, depth, "{value}");
            for depth in [8, depth - 1] {
                options.limits.max_depth = depth;
                assert!(is_limit(from_rdf(&quads, &options)), "{depth}");
            }
        }
    }

    #[test]
    fn a_json_literal_in_rdf_counts_steps_and_can_be_cancelled() {
        let json = NamedNode::new(format!("{RDF}JSON")).unwrap();
        for item in ["[]", "1"] {
            let text = format!("[{}{item}]", format!("{item},").repeat(5000));
            let literal = Literal::new_typed_literal(text, json.clone());
            let quads = [quad("http://a.test/", "http://p.test/", literal)];
            assert!(from_rdf(&quads, &options()).is_ok());
            let mut few = options();
            few.limits.max_steps = 1000;
            assert!(is_limit(from_rdf(&quads, &few)), "{item}");
            // the caller gives up while the literal is being looked at
            let polls = std::sync::atomic::AtomicUsize::new(0);
            let cancelled = Options {
                cancel: Some(Arc::new(move || {
                    polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 5
                })),
                ..options()
            };
            let error = from_rdf(&quads, &cancelled).unwrap_err();
            assert!(matches!(error, JsonLdError::Cancelled), "{item}: {error}");
        }
    }

    #[test]
    fn a_long_path_can_be_cancelled() {
        let path = "a/".repeat(100_000);
        let node = |id: String| json!([{"@id": id, "http://p.test/": [{"@value": 1}]}]);
        let relative = node(path.clone());
        let absolute = node(format!("http://b.test/{path}"));
        let with_base = Options {
            base: Some("http://b.test/".into()),
            ..options()
        };
        assert_eq!(expand(&relative, &with_base).unwrap(), absolute);
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // the caller gives up while the path is being looked at
        let cancelled = |after: usize| {
            let polls = polls.clone();
            polls.store(0, std::sync::atomic::Ordering::Relaxed);
            Options {
                cancel: Some(Arc::new(move || {
                    polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= after
                })),
                ..with_base.clone()
            }
        };
        let error = expand(&relative, &cancelled(100)).unwrap_err();
        assert!(matches!(error, JsonLdError::Cancelled), "{error}");
        // compaction splits the path and then resolves what it made of it
        for after in [100, 500] {
            let error = compact(&absolute, &json!({}), &cancelled(after)).unwrap_err();
            assert!(matches!(error, JsonLdError::Cancelled), "{error}");
        }
        // a base with the long path, which polls some 390 times each time it is walked: two
        // splits and a comparison for the first, and for the second a split, the `../` of
        // each segment and the resolution of both
        let base = format!("http://b.test/{path}");
        for (id, relative, after) in [
            (format!("{base}?q"), "?q".to_string(), 1000),
            ("http://b.test/x".into(), "../".repeat(100_000) + "x", 1400),
        ] {
            let with_base = |options: Options| Options {
                base: Some(base.clone()),
                ..options
            };
            let input = node(id);
            let result = compact(&input, &json!({}), &with_base(options())).unwrap();
            assert_eq!(result["@id"], relative);
            let error = compact(&input, &json!({}), &with_base(cancelled(after))).unwrap_err();
            assert!(matches!(error, JsonLdError::Cancelled), "{error}");
        }
    }

    #[test]
    fn lists_and_the_base_count_before_they_are_made() {
        let mut options = options();
        options.limits.max_bytes = 10_000;
        let map: value::Map = (0..1000).map(|i| (i.to_string(), json!(1))).collect();
        assert!(is_limit(Processor::new(&options).entries(&map)));
        // nothing but the base takes memory here
        assert!(expand(&json!([]), &options).is_ok());
        options.base = Some(format!("http://b.test/{}", "x".repeat(6000)));
        assert!(is_limit(expand(&json!([]), &options)));
        assert!(is_limit(from_rdf_compacted(&options)));
    }

    fn from_rdf_compacted(options: &Options) -> Result<Value> {
        transform_rdf(Vec::<Quad>::new(), &Form::Compacted(json!({})), options)
    }

    #[test]
    fn structures_that_the_algorithms_make_count() {
        let mut options = options();
        options.limits.max_bytes = 1 << 20;
        // the maps of the lists take many times the memory of the empty arrays
        let input = json!({
            "@context": {"p": {"@id": "http://p.test/", "@container": "@list"}},
            "p": vec![json!([]); 5000]
        });
        assert!(is_limit(expand(&input, &options)));
        assert!(expand(&input, &super::options()).is_ok());
        let graphs = json!({
            "@context": {"p": {"@id": "http://p.test/", "@container": "@graph"}},
            "p": vec![json!({"@id": "http://a.test/"}); 2000]
        });
        assert!(is_limit(expand(&graphs, &options)));
    }

    #[test]
    fn long_names_count_wherever_a_context_or_a_type_copies_them() {
        let long = format!("http://long.test/{}", "x".repeat(200_000));
        let mut options = options();
        options.limits.max_bytes = 1 << 20;
        // one long prefix, and an IRI made from it for each type and each term
        let types: Vec<String> = (0..50).map(|i| format!("p:{i}")).collect();
        let typed = json!({
            "@context": {"p": {"@id": long, "@prefix": true}},
            "@type": types
        });
        assert!(is_limit(expand(&typed, &options)));
        let mut terms = json!({"p": {"@id": long, "@prefix": true}});
        for i in 0..50 {
            terms[format!("t{i}")] = json!(format!("p:{i}"));
        }
        assert!(is_limit(compact(&json!([]), &terms, &options)));
        // a mapping that is copied from the local context
        options.limits.max_bytes = 100_000;
        for definition in [
            json!(long),
            json!({"@id": "http://a.test/", "@type": long}),
            json!({"@id": "http://a.test/", "@language": long}),
        ] {
            let context = json!({"@context": {"t": definition}});
            assert!(is_limit(expand(&context, &options)));
        }
    }

    #[test]
    fn nested_collections_keep_to_the_depth() {
        // a list whose only item is a list, and so on
        let quads = |levels: usize| {
            let mut quads = vec![quad("http://a.test/", "http://p.test/", blank("l0"))];
            for i in 0..levels {
                let node = format!("_:l{i}");
                let item: Term = if i + 1 == levels {
                    Literal::from("end").into()
                } else {
                    blank(&format!("l{}", i + 1)).into()
                };
                quads.push(quad(&node, &format!("{RDF}first"), item));
                quads.push(quad(
                    &node,
                    &format!("{RDF}rest"),
                    iri(&format!("{RDF}nil")),
                ));
            }
            quads
        };
        let value = from_rdf(quads(200), &options()).unwrap();
        assert!(value.to_string().contains("end"));
        assert!(is_limit(from_rdf(quads(300), &options())));
        assert!(is_limit(from_rdf(quads(20_000), &options())));
    }

    #[test]
    fn a_set_flag_cancels() {
        let flag = Arc::new(AtomicBool::new(true));
        let options = options().with_cancel_flag(flag);
        let error = expand(&nested(1), &options).unwrap_err();
        assert!(matches!(error, JsonLdError::Cancelled), "{error}");
    }
}

mod expansion {
    use super::*;

    #[test]
    fn containers_expand() {
        let context = json!({
            "@vocab": "http://v.test/",
            "list": {"@container": "@list"},
            "lang": {"@container": "@language"},
            "index": {"@container": "@index"},
            "id": {"@container": "@id"},
            "type": {"@container": "@type"},
            "graph": {"@container": "@graph"},
            "by": {"@container": "@index", "@index": "key"}
        });
        let result = expanded(json!({
            "@context": context,
            "list": ["a", ["b"]],
            "lang": {"en": "hi", "@none": "x"},
            "index": {"i": "v"},
            "id": {"http://i.test/": {"p": 1}},
            "type": {"T": {"p": 1}},
            "graph": {"p": 1},
            "by": {"k": {"p": 1}}
        }));
        let p = json!([{"@value": 1}]);
        assert_eq!(
            result,
            json!([{
                "http://v.test/list": [{"@list": [{"@value": "a"}, {"@list": [{"@value": "b"}]}]}],
                "http://v.test/lang": [{"@value": "x"}, {"@value": "hi", "@language": "en"}],
                "http://v.test/index": [{"@value": "v", "@index": "i"}],
                "http://v.test/id": [{"@id": "http://i.test/", "http://v.test/p": p}],
                "http://v.test/type": [{"@type": ["http://v.test/T"], "http://v.test/p": p}],
                "http://v.test/graph": [{"@graph": [{"http://v.test/p": p}]}],
                "http://v.test/by": [{"http://v.test/key": [{"@value": "k"}], "http://v.test/p": p}]
            }])
        );
    }

    #[test]
    fn nest_reverse_included_and_json_expand() {
        let result = expanded(json!({
            "@context": {
                "@vocab": "http://v.test/",
                "nested": "@nest",
                "child": {"@reverse": "parent"},
                "data": {"@type": "@json"}
            },
            "@id": "http://a.test/",
            "nested": {"p": 1},
            "child": {"@id": "http://b.test/"},
            "data": {"@id": [null, 1.5]},
            "@included": {"@id": "http://c.test/", "p": 2}
        }));
        assert_eq!(
            result,
            json!([{
                "@id": "http://a.test/",
                "http://v.test/p": [{"@value": 1}],
                "@reverse": {"http://v.test/parent": [{"@id": "http://b.test/"}]},
                "http://v.test/data": [{"@value": {"@id": [null, 1.5]}, "@type": "@json"}],
                "@included": [{"@id": "http://c.test/", "http://v.test/p": [{"@value": 2}]}]
            }])
        );
    }

    #[test]
    fn two_entries_for_reverse_collide() {
        expand_fails(
            json!({
                "@context": {"rev": "@reverse", "@vocab": "http://v.test/"},
                "@id": "http://a.test/",
                "@reverse": {"p": {"@id": "http://b.test/"}},
                "rev": {"q": {"@id": "http://c.test/"}}
            }),
            ErrorCode::CollidingKeywords,
        );
    }

    #[test]
    fn free_floating_values_disappear() {
        assert_eq!(
            expanded(json!(["a", {"@value": 1}, {"@id": "http://a.test/"}])),
            json!([])
        );
    }

    #[test]
    fn malformed_documents_fail() {
        let p = "http://p.test/";
        for (value, code) in [
            (json!({"@id": 1}), ErrorCode::InvalidIdValue),
            (json!({"@type": 1}), ErrorCode::InvalidTypeValue),
            (
                json!({p: {"@value": []}}),
                ErrorCode::InvalidValueObjectValue,
            ),
            (
                json!({p: {"@value": 1, "@language": "en"}}),
                ErrorCode::InvalidLanguageTaggedValue,
            ),
            (
                json!({p: {"@value": "a", "http://q.test/": 1}}),
                ErrorCode::InvalidValueObject,
            ),
            (
                json!({p: {"@list": [], "http://q.test/": 1}}),
                ErrorCode::InvalidSetOrListObject,
            ),
            (json!({"@included": "a"}), ErrorCode::InvalidIncludedValue),
            (json!({"@reverse": "a"}), ErrorCode::InvalidReverseValue),
            (
                json!({"@context": {"id": "@id"}, "@id": "http://a.test/", "id": "http://b.test/"}),
                ErrorCode::CollidingKeywords,
            ),
        ] {
            expand_fails(value, code);
        }
    }

    #[test]
    fn the_expand_context_applies_first() {
        let options = Options {
            expand_context: Some(json!({"@context": {"a": "http://a.test/"}})),
            ..options()
        };
        assert_eq!(
            expand(&json!({"a": 1}), &options).unwrap(),
            json!([{"http://a.test/": [{"@value": 1}]}])
        );
    }
}

mod compaction {
    use super::*;

    #[test]
    fn the_most_specific_term_is_chosen() {
        let context = json!({
            "p": "http://p.test/",
            "p_en": {"@id": "http://p.test/", "@language": "en"},
            "p_date": {"@id": "http://p.test/", "@type": "http://date.test/"},
            "p_id": {"@id": "http://p.test/", "@type": "@id"},
            "p_list": {"@id": "http://p.test/", "@container": "@list"}
        });
        let result = compacted(
            json!([{"http://p.test/": [
                {"@value": "plain"},
                {"@value": "hi", "@language": "en"},
                {"@value": "2020", "@type": "http://date.test/"},
                {"@id": "http://x.test/"},
                {"@list": [{"@value": 1}, {"@value": 2}]}
            ]}]),
            context,
        );
        assert_eq!(
            result,
            json!({
                "p": "plain", "p_en": "hi", "p_date": "2020",
                "p_id": "http://x.test/", "p_list": [1, 2]
            })
        );
    }

    #[test]
    fn containers_round_trip() {
        let context = json!({
            "@vocab": "http://v.test/",
            "lang": {"@container": "@language"},
            "index": {"@container": "@index"},
            "id": {"@container": "@id"},
            "type": {"@container": "@type"},
            "graph": {"@container": "@graph"},
            "graphs": {"@container": ["@graph", "@id"]},
            "by": {"@container": "@index", "@index": "key"},
            "nested": {"@nest": "@nest"},
            "child": {"@reverse": "parent"},
            "set": {"@container": "@set"}
        });
        let body = json!({
            "@id": "http://a.test/",
            "@type": "T",
            "lang": {"en": ["a", "b"], "de": "c"},
            "index": {"i": "v", "@none": "w"},
            "id": {"http://i.test/": {"p": 1}},
            "type": {"T": {"p": 1}, "U": "http://u.test/"},
            "graph": {"p": 1},
            "graphs": {"http://g.test/": {"p": 1}},
            "by": {"k": {"p": 1}},
            "@nest": {"nested": 1},
            "child": {"@id": "http://b.test/"},
            "set": [1]
        });
        let mut document = body.clone();
        document["@context"] = context.clone();
        assert_eq!(compacted(document, context), body);
    }

    #[test]
    fn a_reverse_term_can_be_indexed_by_a_property() {
        let context = json!({
            "@vocab": "http://v.test/",
            "states": {"@reverse": "subject", "@container": "@index", "@index": "predicate"},
            "predicate": {"@type": "@vocab"}
        });
        let input = json!({
            "@context": context,
            "@id": "http://a.test/",
            "states": {"knows": {"object": 1}}
        });
        let long = expanded(input.clone());
        assert_eq!(
            long,
            json!([{"@id": "http://a.test/", "@reverse": {"http://v.test/subject": [{
                "http://v.test/predicate": [{"@id": "http://v.test/knows"}],
                "http://v.test/object": [{"@value": 1}]
            }]}}])
        );
        assert_eq!(compact(&long, &context, &options()).unwrap(), input);
    }

    #[test]
    fn a_property_index_is_found_by_its_term() {
        for ty in ["@vocab", "@id", "http://t.test/"] {
            // another term for the property, which untyped values take
            let context = json!({
                "@vocab": "http://v.test/",
                "states": {"@container": "@index", "@index": "kind"},
                "kind": {"@type": ty},
                "k": "kind"
            });
            let input = json!({
                "@context": context,
                "states": {"http://k.test/": {"object": 1}, "@none": {"k": "text"}}
            });
            let long = expanded(input.clone());
            let result = compact(&long, &context, &options()).unwrap();
            assert_eq!(result, input, "{ty}");
        }
    }

    #[test]
    fn a_property_index_that_is_an_iri_is_compacted() {
        // a prefix need not have the form of a scheme
        for index in ["http://v.test/kind", "v:kind", "v_1:kind"] {
            // the IRI is a term of its own, and has a shorter one
            let context = json!({
                "@vocab": "http://v.test/",
                "v": "http://v.test/",
                "v_1": "http://v.test/",
                "states": {"@container": "@index", "@index": index},
                (index): {},
                "k": "http://v.test/kind"
            });
            let input = json!({"@context": context, "states": {"x": {"object": 1}}});
            let long = expanded(input.clone());
            let result = compact(&long, &context, &options()).unwrap();
            assert_eq!(result, input, "{index}");
        }
    }

    #[test]
    fn iris_are_relative_to_the_base() {
        let input = json!([{"@id": "http://b.test/x", "http://p.test/": [{"@value": 1}]}]);
        let relative = Options {
            base: Some("http://b.test/".into()),
            ..options()
        };
        assert_eq!(compact(&input, &json!({}), &relative).unwrap()["@id"], "x");
        let absolute = Options {
            compact_to_relative: false,
            ..relative
        };
        assert_eq!(
            compact(&input, &json!({}), &absolute).unwrap()["@id"],
            "http://b.test/x"
        );
    }

    #[test]
    fn arrays_stay_when_asked() {
        let options = Options {
            compact_arrays: false,
            ..options()
        };
        let input = json!([{"http://p.test/": [{"@value": 1}]}]);
        assert_eq!(
            compact(&input, &json!({"p": "http://p.test/"}), &options).unwrap(),
            json!({"@context": {"p": "http://p.test/"}, "@graph": [{"p": [1]}]})
        );
    }

    #[test]
    fn json_literals_keep_their_shape() {
        let context = json!({"e": {"@id": "http://e.test/", "@type": "@json"}});
        for literal in [json!([{"a": 1}]), json!(null), json!([]), json!("s")] {
            let input = json!([{"http://e.test/": [{"@value": literal, "@type": "@json"}]}]);
            assert_eq!(
                compacted(input, context.clone()),
                json!({"e": literal}),
                "{literal}"
            );
        }
    }

    #[test]
    fn json_literals_of_one_property_stay_apart() {
        for container in [json!(null), json!("@set"), json!("@index")] {
            let mut term = json!({"@id": "http://e.test/", "@type": "@json"});
            if !container.is_null() {
                term["@container"] = container;
            }
            let context = json!({"e": term});
            for literals in [
                [json!([1, 2]), json!([3])],
                [json!([]), json!([[]])],
                [json!(1), json!("s")],
                [json!(null), json!({"a": [1]})],
            ] {
                let values = literals.map(|v| json!({"@value": v, "@type": "@json"}));
                let input = json!([{"http://e.test/": values}]);
                let result = compact(&input, &context, &options()).unwrap();
                let mut again = expanded(result.clone());
                let sorted = |v: &mut Value| {
                    v.as_array_mut().unwrap().sort_by_key(ToString::to_string);
                    v.clone()
                };
                assert_eq!(
                    sorted(&mut again[0]["http://e.test/"]),
                    sorted(&mut json!(values)),
                    "{result}"
                );
            }
        }
        // the term is the IRI itself, so there is no other key for the second literal
        let context = json!({"http://e.test/": {"@type": "@json"}});
        let value = json!({"@value": [1], "@type": "@json"});
        let input = json!([{"http://e.test/": [value, {"@value": 2, "@type": "@json"}]}]);
        let error = compact(&input, &context, &options()).unwrap_err();
        assert!(matches!(error, JsonLdError::Unsupported(_)), "{error}");
    }

    #[test]
    fn a_second_list_is_not_lost() {
        let context = json!({"l": {"@id": "http://l.test/", "@container": "@list"}});
        let input = json!([{"http://l.test/": [
            {"@list": [{"@value": 1}]}, {"@list": [{"@value": 2}]}
        ]}]);
        let result = compact(&input, &context, &options()).unwrap();
        assert_eq!(result["l"], json!([1]));
        assert_eq!(result["http://l.test/"], json!({"@list": [2]}));
        let mut again = expanded(result);
        let lists = again[0]["http://l.test/"].as_array_mut().unwrap();
        lists.sort_by_key(ToString::to_string);
        assert_eq!(json!(lists), input[0]["http://l.test/"]);
    }

    #[test]
    fn a_language_map_does_not_hide_a_direction() {
        let context = json!({"l": {"@id": "http://l.test/", "@container": "@language"}});
        let value = json!({"@value": "a", "@language": "ar", "@direction": "rtl"});
        let result = compacted(json!([{"http://l.test/": [value]}]), context);
        assert_eq!(result, json!({"http://l.test/": value}));
    }

    #[test]
    fn an_iri_that_reads_as_a_compact_iri_fails() {
        let context = json!({"tag": {"@id": "http://t.test/", "@prefix": true}});
        let input = json!([{"@id": "http://a.test/", "tag:x": [{"@value": 1}]}]);
        let error = compact(&input, &context, &options());
        // the input itself has no context, so `tag:x` is an absolute IRI
        assert_eq!(
            error.unwrap_err().code(),
            Some(ErrorCode::IriConfusedWithPrefix)
        );
    }

    #[test]
    fn nothing_compacts_to_an_empty_map() {
        assert_eq!(
            compact(&json!([]), &json!({}), &options()).unwrap(),
            json!({})
        );
    }
}

mod flattening {
    use super::*;

    #[test]
    fn nodes_merge_and_blank_nodes_get_new_labels() {
        let input = json!([
            {"@id": "http://a.test/", "http://p.test/": [
                {"@value": 1},
                {"@id": "_:z", "http://q.test/": [{"@value": 2}]}
            ]},
            {"@id": "http://a.test/", "@type": ["_:z"], "http://p.test/": [
                {"@value": 1}, {"@list": [{"http://q.test/": [{"@value": 3}]}]}
            ]}
        ]);
        assert_eq!(
            flatten(&input, None, &options()).unwrap(),
            json!([
                {"@id": "_:b0", "http://q.test/": [{"@value": 2}]},
                {"@id": "_:b1", "http://q.test/": [{"@value": 3}]},
                {"@id": "http://a.test/", "@type": ["_:b0"], "http://p.test/": [
                    {"@value": 1}, {"@id": "_:b0"}, {"@list": [{"@id": "_:b1"}]}
                ]}
            ])
        );
    }

    #[test]
    fn named_graphs_and_reverse_properties_flatten() {
        let input = json!([{
            "@id": "http://g.test/",
            "@graph": [{"@id": "http://a.test/", "http://p.test/": [{"@value": 1}]}],
            "@reverse": {"http://r.test/": [{"@id": "http://b.test/"}]}
        }]);
        assert_eq!(
            flatten(&input, None, &options()).unwrap(),
            json!([
                {"@id": "http://b.test/", "http://r.test/": [{"@id": "http://g.test/"}]},
                {"@id": "http://g.test/",
                 "@graph": [{"@id": "http://a.test/", "http://p.test/": [{"@value": 1}]}]}
            ])
        );
    }

    #[test]
    fn a_context_compacts_into_a_graph() {
        let input = json!({"@id": "http://a.test/", "http://p.test/": 1});
        let context = json!({"p": "http://p.test/"});
        assert_eq!(
            flatten(&input, Some(&context), &options()).unwrap(),
            json!({"@context": context, "@graph": [{"@id": "http://a.test/", "p": 1}]})
        );
    }

    #[test]
    fn two_indexes_of_a_node_conflict() {
        let input = json!([
            {"@id": "http://a.test/", "@index": "x", "http://p.test/": 1},
            {"@id": "http://a.test/", "@index": "y", "http://p.test/": 1}
        ]);
        let error = flatten(&input, None, &options()).unwrap_err();
        assert_eq!(error.code(), Some(ErrorCode::ConflictingIndexes));
    }
}

mod to_quads {
    use super::*;

    fn object_of(value: Value, options: &Options) -> String {
        let input = json!({"@id": "http://a.test/", "http://p.test/": value});
        let quads = to_rdf(&input, options).unwrap();
        assert_eq!(quads.len(), 1, "{quads:?}");
        quads[0].object.to_string()
    }

    #[test]
    fn values_become_literals() {
        for (value, literal) in [
            (json!("s"), "\"s\"".to_string()),
            (json!(true), format!("\"true\"^^<{XSD}boolean>")),
            (json!(5), format!("\"5\"^^<{XSD}integer>")),
            (json!(5.0), format!("\"5\"^^<{XSD}integer>")),
            (json!(-0.0), format!("\"0\"^^<{XSD}integer>")),
            (json!(5.5), format!("\"5.5E0\"^^<{XSD}double>")),
            (json!(1e21), format!("\"1.0E21\"^^<{XSD}double>")),
            (
                json!({"@value": 5, "@type": format!("{XSD}double")}),
                format!("\"5.0E0\"^^<{XSD}double>"),
            ),
            (
                json!({"@value": {"b": 1.0, "a": [2e21]}, "@type": "@json"}),
                format!("\"{{\\\"a\\\":[2e+21],\\\"b\\\":1}}\"^^<{RDF}JSON>"),
            ),
            (json!({"@value": "x", "@language": "en"}), "\"x\"@en".into()),
            (
                json!({"@value": "x", "@language": "en", "@direction": "rtl"}),
                "\"x\"@en".into(),
            ),
            (json!({"@list": []}), format!("<{RDF}nil>")),
        ] {
            assert_eq!(object_of(value, &options()), literal);
        }
    }

    #[test]
    fn directions_take_the_chosen_form() {
        let value = json!({"@value": "x", "@language": "AR", "@direction": "rtl"});
        let i18n = Options {
            rdf_direction: Some(RdfDirection::I18nDatatype),
            ..options()
        };
        assert_eq!(
            object_of(value.clone(), &i18n),
            "\"x\"^^<https://www.w3.org/ns/i18n#ar_rtl>"
        );
        let compound = Options {
            rdf_direction: Some(RdfDirection::CompoundLiteral),
            ..options()
        };
        let input = json!({"@id": "http://a.test/", "http://p.test/": value});
        let quads = to_rdf(&input, &compound).unwrap();
        assert_eq!(quads.len(), 4);
        let back = from_rdf(&quads, &compound).unwrap();
        assert_eq!(
            back,
            json!([{"@id": "http://a.test/", "http://p.test/": [
                {"@value": "x", "@language": "ar", "@direction": "rtl"}
            ]}])
        );
    }

    #[test]
    fn malformed_terms_are_dropped() {
        let input = json!([
            {"@id": "relative", "http://p.test/": 1},
            {"@id": "http://a.test/", "@type": ["bad iri:x"], "http://p.test/": [
                {"@id": "relative"}, {"@value": "x", "@language": "not a tag"}
            ]}
        ]);
        assert!(to_rdf(&input, &options()).unwrap().is_empty());
    }

    #[test]
    fn blank_predicates_need_generalized_rdf() {
        let input = json!([{"@id": "http://a.test/", "_:p": [{"@value": 1}]}]);
        assert!(to_rdf(&input, &options()).unwrap().is_empty());
        assert_eq!(to_generalized_rdf(&input, &options()).unwrap().len(), 1);
    }

    #[test]
    fn a_dropped_blank_predicate_leaves_nothing_behind() {
        let options = Options {
            rdf_direction: Some(RdfDirection::CompoundLiteral),
            ..options()
        };
        let input = json!([{"@id": "http://a.test/", "_:p": [
            {"@list": [{"@value": 1}, {"@value": 2}]},
            {"@value": "a", "@direction": "rtl"}
        ]}]);
        assert!(to_rdf(&input, &options).unwrap().is_empty());
        // two list nodes of two triples each, two of the literal, and the two statements
        assert_eq!(to_generalized_rdf(&input, &options).unwrap().len(), 8);
    }
}

mod from_quads {
    use super::*;

    fn list_quads() -> Vec<Quad> {
        let first = format!("{RDF}first");
        let rest = format!("{RDF}rest");
        vec![
            quad("http://a.test/", "http://p.test/", blank("l1")),
            quad("_:l1", &first, blank("inner")),
            quad("_:l1", &rest, blank("l2")),
            quad("_:l2", &first, Literal::from("b")),
            quad("_:l2", &rest, iri(&format!("{RDF}nil"))),
            quad("_:inner", &first, Literal::from("a")),
            quad("_:inner", &rest, iri(&format!("{RDF}nil"))),
        ]
    }

    #[test]
    fn collections_become_nested_lists() {
        let expected = json!([{"@id": "http://a.test/", "http://p.test/": [
            {"@list": [{"@list": [{"@value": "a"}]}, {"@value": "b"}]}
        ]}]);
        let mut quads = list_quads();
        assert_eq!(from_rdf(&quads, &options()).unwrap(), expected);
        // the order of the quads and a repeated quad make no difference
        quads.reverse();
        quads.push(quads[6].clone());
        assert_eq!(from_rdf(&quads, &options()).unwrap(), expected);
    }

    #[test]
    fn a_shared_list_stays_a_chain_of_nodes() {
        let mut quads = list_quads();
        quads.push(quad("http://b.test/", "http://p.test/", blank("l1")));
        let result = from_rdf(&quads, &options()).unwrap();
        let ids: Vec<_> = result
            .as_array()
            .unwrap()
            .iter()
            .map(|n| &n["@id"])
            .collect();
        assert!(ids.contains(&&json!("_:l1")), "{result}");
        let again = to_rdf(&result, &options()).unwrap();
        assert_eq!(again.len(), quads.len());
    }

    #[test]
    fn a_list_node_described_in_another_graph_keeps_its_label() {
        let mut quads = list_quads();
        let mut other = quad("_:l2", "http://q.test/", Literal::from("x"));
        other.graph_name = iri("http://g.test/").into();
        quads.push(other);
        let result = from_rdf(&quads, &options()).unwrap();
        assert!(result.to_string().contains("_:l2"), "{result}");
        assert_eq!(to_rdf(&result, &options()).unwrap().len(), quads.len());
    }

    #[test]
    fn lists_that_hold_each_other_stay_nodes() {
        let first = format!("{RDF}first");
        let rest = format!("{RDF}rest");
        let nil = iri(&format!("{RDF}nil"));
        let quads = [
            quad("_:a", &first, blank("b")),
            quad("_:a", &rest, nil.clone()),
            quad("_:b", &first, blank("a")),
            quad("_:b", &rest, nil),
        ];
        let result = from_rdf(&quads, &options()).unwrap();
        assert_eq!(to_rdf(&result, &options()).unwrap().len(), 4);
    }

    #[test]
    fn native_types_are_opt_in_and_exact() {
        let typed = |v: &str, t: &str| Literal::new_typed_literal(v, iri(&format!("{XSD}{t}")));
        let native = Options {
            use_native_types: true,
            ..options()
        };
        let value = |l: &Literal, options: &Options| {
            let quads = [quad("http://a.test/", "http://p.test/", l.clone())];
            from_rdf(&quads, options).unwrap()[0]["http://p.test/"][0].clone()
        };
        let one = typed("1", "integer");
        assert_eq!(
            value(&one, &options()),
            json!({"@value": "1", "@type": format!("{XSD}integer")})
        );
        assert_eq!(value(&one, &native), json!({"@value": 1}));
        assert_eq!(
            value(&typed("true", "boolean"), &native),
            json!({"@value": true})
        );
        assert_eq!(
            value(&typed("5.5E0", "double"), &native),
            json!({"@value": 5.5})
        );
        for (lexical, ty) in [
            ("99999999999999999999999", "integer"),
            ("one", "integer"),
            ("INF", "double"),
            ("TRUE", "boolean"),
        ] {
            assert_eq!(
                value(&typed(lexical, ty), &native),
                json!({"@value": lexical, "@type": format!("{XSD}{ty}")})
            );
        }
    }

    #[test]
    fn rdf_type_can_stay_a_property() {
        let quads = [quad(
            "http://a.test/",
            &format!("{RDF}type"),
            iri("http://t.test/"),
        )];
        assert_eq!(
            from_rdf(&quads, &options()).unwrap(),
            json!([{"@id": "http://a.test/", "@type": ["http://t.test/"]}])
        );
        let options = Options {
            use_rdf_type: true,
            ..options()
        };
        assert_eq!(
            from_rdf(&quads, &options).unwrap(),
            json!([{"@id": "http://a.test/", format!("{RDF}type"): [{"@id": "http://t.test/"}]}])
        );
    }

    #[test]
    fn invalid_json_literals_and_triple_terms_fail() {
        let literal = Literal::new_typed_literal("{", iri(&format!("{RDF}JSON")));
        let error = from_rdf(
            [quad("http://a.test/", "http://p.test/", literal)],
            &options(),
        );
        assert_eq!(
            error.unwrap_err().code(),
            Some(ErrorCode::InvalidJsonLiteral)
        );
        let triple = Triple::new(
            iri("http://s.test/"),
            iri("http://p.test/"),
            Literal::from("o"),
        );
        let term = Term::Triple(Box::new(triple));
        let error = from_rdf([quad("http://a.test/", "http://p.test/", term)], &options());
        assert!(matches!(error, Err(JsonLdError::Unsupported(_))));
    }

    #[test]
    fn a_dataset_round_trips() {
        let mut quads = vec![
            quad("http://a.test/", "http://p.test/", Literal::from("x")),
            quad("http://a.test/", "http://p.test/", iri("http://b.test/")),
        ];
        let mut named = quad("http://b.test/", "http://p.test/", Literal::from(true));
        named.graph_name = iri("http://g.test/").into();
        quads.push(named);
        let context = json!({"p": {"@id": "http://p.test/", "@container": "@set"}});
        let compact = transform_rdf(&quads, &Form::Compacted(context), &options()).unwrap();
        let again = to_rdf(&compact, &options()).unwrap();
        assert_eq!(lines(&again), lines(&quads));
    }
}

mod framing {
    use super::*;

    fn library() -> Value {
        json!({
            "@context": {"@vocab": "http://v.test/", "contains": {"@type": "@id"}},
            "@graph": [
                {"@id": "http://l.test/", "@type": "Library", "contains": "http://b.test/"},
                {"@id": "http://b.test/", "@type": "Book", "title": "B",
                 "contains": "http://c.test/"},
                {"@id": "http://c.test/", "@type": "Chapter", "title": "C"}
            ]
        })
    }

    fn vocab() -> Value {
        json!({"@vocab": "http://v.test/"})
    }

    #[test]
    fn nodes_embed_below_the_match() {
        assert_eq!(
            framed(library(), json!({"@context": vocab(), "@type": "Library"})),
            json!({
                "@id": "http://l.test/", "@type": "Library",
                "contains": {
                    "@id": "http://b.test/", "@type": "Book", "title": "B",
                    "contains": {"@id": "http://c.test/", "@type": "Chapter", "title": "C"}
                }
            })
        );
    }

    #[test]
    fn explicit_frames_leave_out_what_they_do_not_name() {
        assert_eq!(
            framed(
                library(),
                json!({
                    "@context": vocab(), "@type": "Book", "@explicit": true,
                    "title": {}, "isbn": {"@default": "none"}, "year": {},
                    "author": {"@omitDefault": true}
                })
            ),
            json!({
                "@id": "http://b.test/", "@type": "Book",
                "title": "B", "isbn": "none", "year": null
            })
        );
    }

    #[test]
    fn embed_never_and_wildcards() {
        let result = framed(
            library(),
            json!({"@context": vocab(), "contains": {"@embed": "@never"}, "title": {}}),
        );
        assert_eq!(
            result["@graph"],
            json!([
                {"@id": "http://b.test/", "@type": "Book", "title": "B",
                 "contains": {"@id": "http://c.test/"}},
                {"@id": "http://c.test/", "@type": "Chapter", "title": "C", "contains": null},
                {"@id": "http://l.test/", "@type": "Library", "title": null,
                 "contains": {"@id": "http://b.test/"}}
            ])
        );
        let all = json!({"@context": vocab(), "@requireAll": true, "contains": {}, "title": {}});
        assert_eq!(framed(library(), all)["@id"], "http://b.test/");
    }

    #[test]
    fn once_and_always_differ_at_the_second_reference() {
        let input = json!({
            "@context": vocab(),
            "@id": "http://a.test/", "@type": "T",
            "p": {"@id": "http://x.test/", "n": 1},
            "q": {"@id": "http://x.test/"}
        });
        let frame = |embed: &str| json!({"@context": vocab(), "@type": "T", "@embed": embed});
        let full = json!({"@id": "http://x.test/", "n": 1});
        let once = framed(input.clone(), frame("@once"));
        assert_eq!(
            (&once["p"], &once["q"]),
            (&full, &json!({"@id": "http://x.test/"}))
        );
        let always = framed(input, frame("@always"));
        assert_eq!((&always["p"], &always["q"]), (&full, &full));
    }

    #[test]
    fn cycles_end_with_a_reference() {
        let input = json!({
            "@context": vocab(),
            "@id": "http://a.test/", "@type": "T",
            "p": {"@id": "http://b.test/", "p": {"@id": "http://a.test/"}}
        });
        assert_eq!(
            framed(
                input,
                json!({"@context": vocab(), "@type": "T", "@embed": "@always"})
            ),
            json!({
                "@id": "http://a.test/", "@type": "T",
                "p": {"@id": "http://b.test/", "p": {"@id": "http://a.test/"}}
            })
        );
    }

    #[test]
    fn reverse_properties_embed_the_referring_nodes() {
        let result = framed(
            library(),
            json!({
                "@context": {
                    "@vocab": "http://v.test/", "within": {"@reverse": "contains"}
                },
                "@type": "Chapter", "within": {"@embed": "@never"}
            }),
        );
        assert_eq!(
            result,
            json!({
                "@id": "http://c.test/", "@type": "Chapter", "title": "C",
                "within": {"@id": "http://b.test/"}
            })
        );
    }

    #[test]
    fn a_node_matches_both_the_id_and_the_type_of_a_frame() {
        let input = json!([
            {"@id": "http://a.test/", "@type": ["http://v.test/A"], "http://v.test/p": [{"@value": 1}]},
            {"@id": "http://b.test/", "@type": ["http://v.test/B"]}
        ]);
        let ids = |frame_: Value| {
            let result = framed(input.clone(), frame_);
            result.get("@id").cloned().unwrap_or_default()
        };
        let a = json!("http://a.test/");
        assert_eq!(ids(json!({"@id": a, "@type": "http://v.test/A"})), a);
        assert_eq!(
            ids(json!({"@id": a, "@type": "http://v.test/B"})),
            json!(null)
        );
        assert_eq!(
            ids(json!({"@id": "http://c.test/", "@type": "http://v.test/A"})),
            json!(null)
        );
        // one more property need not match, unless the frame wants it missing
        let typed = |p: Value| json!({"@type": "http://v.test/A", "http://v.test/p": p});
        assert_eq!(ids(typed(json!({"@value": 2}))), a);
        assert_eq!(ids(typed(json!([]))), json!(null));
    }

    #[test]
    fn values_and_nodes_match_by_pattern() {
        let titled = json!({"@context": vocab(), "title": "C"});
        assert_eq!(framed(library(), titled)["@id"], "http://c.test/");
        let deep = json!({"@context": vocab(), "contains": {"@type": "Chapter"}});
        assert_eq!(framed(library(), deep)["@id"], "http://b.test/");
        let absent = json!({"@context": vocab(), "contains": []});
        assert_eq!(framed(library(), absent)["@id"], "http://c.test/");
        let by_id = json!({"@context": vocab(), "@id": ["http://b.test/"]});
        assert_eq!(framed(library(), by_id)["@id"], "http://b.test/");
    }

    #[test]
    fn blank_identifiers_used_once_are_pruned() {
        let input = json!({"@context": vocab(), "@type": "T", "p": {"n": 1}});
        let frame_ = json!({"@context": vocab(), "@type": "T"});
        assert_eq!(
            framed(input.clone(), frame_.clone()),
            json!({"@type": "T", "p": {"n": 1}})
        );
        let keep = Options {
            prune_blank_node_identifiers: false,
            omit_graph: false,
            ..options()
        };
        let result = frame(&input, &frame_, &keep).unwrap();
        assert_eq!(result["@graph"][0]["@id"], "_:b0");
    }

    #[test]
    fn a_graph_in_the_frame_selects_the_default_graph() {
        let input = json!({
            "@context": vocab(),
            "@id": "http://g.test/", "@type": "G",
            "@graph": {"@id": "http://a.test/", "@type": "A", "n": 1}
        });
        let merged = json!({"@context": vocab(), "@type": "A"});
        assert_eq!(framed(input.clone(), merged)["@id"], "http://a.test/");
        let default = json!({"@context": vocab(), "@graph": {"@type": "A"}});
        assert_eq!(framed(input.clone(), default), json!({}));
        let nested = json!({"@context": vocab(), "@type": "G", "@graph": {"@type": "A"}});
        assert_eq!(
            framed(input, nested)["@graph"],
            json!([{"@id": "http://a.test/", "@type": "A", "n": 1}])
        );
    }

    #[test]
    fn invalid_frames_fail() {
        for (invalid, code) in [
            (json!([{}, {}]), ErrorCode::InvalidFrame),
            (json!("x"), ErrorCode::InvalidFrame),
            (json!({"@id": "_:b0"}), ErrorCode::InvalidFrame),
            (json!({"@type": "_:b0"}), ErrorCode::InvalidFrame),
            (json!({"@embed": "@last"}), ErrorCode::InvalidEmbedValue),
        ] {
            let error = frame(&library(), &invalid, &options()).unwrap_err();
            assert_eq!(error.code(), Some(code), "{invalid}");
        }
    }
}

#[test]
fn borrowed_quad_producers_share_the_iterator_limits_and_errors() {
    let q = quad("http://ex/a", "http://ex/p", blank("b"));
    let form = Form::Expanded;
    let run =
        |options: &Options| try_transform_rdf_with::<JsonLdError>(|push| push(&q), &form, options);
    assert_eq!(
        run(&options()).unwrap(),
        transform_rdf([&q], &form, &options()).unwrap()
    );
    let cancelled = options().with_cancel_flag(Arc::new(AtomicBool::new(true)));
    assert!(matches!(run(&cancelled), Err(JsonLdError::Cancelled)));
    let mut limited = options();
    limited.memory = Some(Arc::new(|_| false));
    assert!(matches!(run(&limited), Err(JsonLdError::Limit { .. })));
    let result = try_transform_rdf_with::<JsonLdError>(
        |push| {
            push(&q)?;
            Err(JsonLdError::Unsupported("source stopped".into()))
        },
        &form,
        &options(),
    );
    assert!(
        matches!(result, Err(JsonLdError::Unsupported(message)) if message == "source stopped")
    );
}
