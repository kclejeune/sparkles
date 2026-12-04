#![cfg(feature = "text")]

use sparkles_text::entity::{
    DEFAULT_GRAPH_IRI, ENTITY_FORMAT_VERSION, LEGACY_FORMAT_VERSION_V1, LEGACY_FORMAT_VERSION_V2,
    MAX_BM25F_K1, MAX_FIELD_BOOST, META_FILE_NAME, MIN_WRITER_HEAP_BYTES, encode_meta,
};
use sparkles_text::{
    Analyzer, Bm25fParams, EntityConfig, EntityDocument, EntityError, EntityFieldConfig, EntityId,
    EntityIndex, EntityMemoryBudget, EntitySearchOptions, GraphFilter, standard_analyzer,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("sparkles-text-{tag}-{pid}-{id}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn test_budget() -> EntityMemoryBudget {
    EntityMemoryBudget {
        writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
        max_staging_bytes: 4 * 1024 * 1024,
        max_pending_deletes: 16_384,
        max_hits: 100_000,
    }
}

fn subjects(hits: &[sparkles_text::EntityHit]) -> Vec<&str> {
    hits.iter().map(|h| h.id.subject.as_str()).collect()
}

#[test]
fn multi_field_indexing_and_f03_item35_acceptance() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("name", ["http://www.w3.org/2000/01/rdf-schema#label"])
            .with_boost(2.0),
        EntityFieldConfig::new("body", ["http://schema.org/description"]).with_boost(1.0),
    ]);

    let mut idx = EntityIndex::in_ram_with_budget(cfg.clone(), test_budget()).unwrap();

    let e1 = EntityDocument::from_predicate_values(
        EntityId::new("http://example.org/quokka"),
        &cfg,
        [
            ("http://www.w3.org/2000/01/rdf-schema#label", "Quokka"),
            (
                "http://schema.org/description",
                "Small macropod marsupial native to southwestern Australia",
            ),
        ],
    );
    let e2 = EntityDocument::from_predicate_values(
        EntityId::new("http://example.org/label_only"),
        &cfg,
        [
            (
                "http://www.w3.org/2000/01/rdf-schema#label",
                "Quokka marsupial",
            ),
            (
                "http://schema.org/description",
                "Nocturnal island herbivore",
            ),
        ],
    );
    let e3 = EntityDocument::new(EntityId::new("http://example.org/platypus"))
        .with_field("name", "Platypus")
        .with_field("body", "Semi-aquatic egg-laying mammal");

    idx.upsert_entity(e1).unwrap();
    idx.upsert_entity(e2).unwrap();
    idx.upsert_entity(e3).unwrap();
    idx.commit().unwrap();

    assert_eq!(idx.num_entities().unwrap(), 3);

    let hits = idx
        .search(
            "name:quokka AND body:marsupial",
            &EntitySearchOptions::new(),
        )
        .unwrap();
    assert_eq!(subjects(&hits), vec!["http://example.org/quokka"]);
    assert_eq!(hits[0].rank, 1);

    let hits = idx.search("quokka", &EntitySearchOptions::new()).unwrap();
    assert_eq!(
        subjects(&hits),
        vec!["http://example.org/quokka", "http://example.org/label_only"]
    );

    let name_stats = idx.field_stats("name").unwrap();
    let body_stats = idx.field_stats("body").unwrap();
    assert_eq!(name_stats.entity_docs, 3);
    assert_eq!(name_stats.total_tokens, 4);
    assert_eq!(body_stats.entity_docs, 3);
    assert!(body_stats.total_tokens > name_stats.total_tokens);

    assert_eq!(
        idx.entity_field_length(&EntityId::new("http://example.org/quokka"), "name")
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        idx.entity_field_length(&EntityId::new("http://example.org/label_only"), "name")
            .unwrap(),
        Some(2)
    );
    assert_eq!(
        idx.entity_field_length(&EntityId::new("http://example.org/quokka"), "body")
            .unwrap(),
        Some(7)
    );
}

#[test]
fn per_field_analyzer_selection() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("en_title", ["ex:enTitle"])
            .with_analyzer(Analyzer::EnglishLucene)
            .with_boost(2.0),
        EntityFieldConfig::new("fr_desc", ["ex:frDesc"])
            .with_analyzer(Analyzer::FrenchLight)
            .with_boost(1.0),
        EntityFieldConfig::new("code", ["ex:code"]).with_boost(1.5),
        EntityFieldConfig::new("cjk_name", ["ex:cjkName"])
            .with_analyzer(Analyzer::Cjk)
            .with_boost(1.0),
    ]);

    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:doc1"))
            .with_field("en_title", "Running quickly in the forest")
            .with_field("fr_desc", "L'homme mangeait des pommes")
            .with_field("code", "café-alpha")
            .with_field("cjk_name", "東京大学"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:doc2"))
            .with_field("en_title", "Static compilation guide")
            .with_field("fr_desc", "Les chats dorment")
            .with_field("code", "running the server"),
    )
    .unwrap();
    idx.commit().unwrap();

    assert_eq!(
        subjects(
            &idx.search("en_title:run", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:doc1"]
    );
    assert!(
        idx.search("code:run", &EntitySearchOptions::new())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        subjects(
            &idx.search("code:running", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:doc2"]
    );

    let hits = idx.search("running", &EntitySearchOptions::new()).unwrap();
    assert_eq!(hits.len(), 2);
    assert!(subjects(&hits).contains(&"ex:doc1"));
    assert!(subjects(&hits).contains(&"ex:doc2"));

    assert_eq!(
        subjects(
            &idx.search("fr_desc:homme", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:doc1"]
    );
    assert_eq!(
        subjects(
            &idx.search("code:cafe", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:doc1"]
    );
    assert_eq!(
        subjects(
            &idx.search("cjk_name:東京", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:doc1"]
    );

    assert!(matches!(
        idx.search("en_title:the", &EntitySearchOptions::new()),
        Err(EntityError::QueryParse(_))
    ));
    assert_eq!(
        subjects(&idx.search("the", &EntitySearchOptions::new()).unwrap()),
        vec!["ex:doc2"]
    );
}

#[test]
fn bm25f_boost_ordering_saturation_and_field_length_normalization() {
    let k1 = 1.2f32;
    let b = 0.75f32;
    let w_title = 3.0f32;
    let w_body = 1.0f32;

    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(w_title),
        EntityFieldConfig::new("body", ["ex:body"]).with_boost(w_body),
    ])
    .with_bm25f(Bm25fParams { k1, b });

    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:both"))
            .with_field("title", "rare quokka")
            .with_field("body", "rare quokka"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:title_hit"))
            .with_field("title", "rare quokka")
            .with_field("body", "other words"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:body_hit"))
            .with_field("title", "other words")
            .with_field("body", "rare quokka"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:noise"))
            .with_field("title", "alpha beta")
            .with_field("body", "gamma delta"),
    )
    .unwrap();
    idx.commit().unwrap();

    let hits = idx.search("quokka", &EntitySearchOptions::new()).unwrap();
    assert_eq!(
        subjects(&hits),
        vec!["ex:both", "ex:title_hit", "ex:body_hit"]
    );
    assert_eq!(hits[0].rank, 1);
    assert_eq!(hits[1].rank, 2);
    assert_eq!(hits[2].rank, 3);

    let s_both = hits[0].score;
    let s_title = hits[1].score;
    let s_body = hits[2].score;

    assert!(s_title > s_body);
    assert!(s_both > s_title);
    assert!(s_both < s_title + s_body);

    let expected_title_over_body =
        ((w_title * (k1 + 1.0)) / (w_title + k1)) / ((w_body * (k1 + 1.0)) / (w_body + k1));
    let expected_both_over_body = (((w_title + w_body) * (k1 + 1.0)) / (w_title + w_body + k1))
        / ((w_body * (k1 + 1.0)) / (w_body + k1));
    assert!(((s_title / s_body) - expected_title_over_body).abs() < 1e-4);
    assert!(((s_both / s_body) - expected_both_over_body).abs() < 1e-4);

    let exp = idx
        .explain(
            "quokka",
            &EntitySearchOptions::new(),
            &EntityId::new("ex:both"),
        )
        .unwrap()
        .expect("explanation");
    assert!(exp.contains("BM25F"));

    let cfg_b = EntityConfig::new(vec![
        EntityFieldConfig::new("normed", ["ex:n"]).with_b(0.75),
        EntityFieldConfig::new("flat", ["ex:f"]).with_b(0.0),
    ]);
    let mut idx_b = EntityIndex::in_ram_with_budget(cfg_b, test_budget()).unwrap();
    idx_b
        .upsert_entity(
            EntityDocument::new(EntityId::new("ex:short"))
                .with_field("normed", "wombat")
                .with_field("flat", "wombat"),
        )
        .unwrap();
    idx_b
        .upsert_entity(
            EntityDocument::new(EntityId::new("ex:long"))
                .with_field(
                    "normed",
                    "wombat alpha beta gamma delta epsilon zeta eta theta iota",
                )
                .with_field(
                    "flat",
                    "wombat alpha beta gamma delta epsilon zeta eta theta iota",
                ),
        )
        .unwrap();
    idx_b.commit().unwrap();

    let normed_hits = idx_b
        .search("normed:wombat", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&normed_hits), vec!["ex:short", "ex:long"]);
    assert!(normed_hits[0].score > normed_hits[1].score);

    let flat_hits = idx_b
        .search("flat:wombat", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(flat_hits.len(), 2);
    assert!((flat_hits[0].score - flat_hits[1].score).abs() < 1e-5);
    assert_eq!(flat_hits[0].rank, 1);
    assert_eq!(flat_hits[1].rank, 1);
    assert_eq!(subjects(&flat_hits), vec!["ex:long", "ex:short"]);
}

/// P2 #1: Exact distinct-entity DF prevents rarity inversions on correlated corpora.
#[test]
fn bm25f_exact_distinct_entity_df_on_correlated_corpus() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(1.0),
        EntityFieldConfig::new("body", ["ex:body"]).with_boost(1.0),
    ]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();

    // 10 entities of identical per-field lengths (1 token each):
    // - "rare" appears in BOTH title and body of entities 0..4 -> exact distinct DF = 4
    //   (an independence approximation would estimate 10*(1 - 0.6*0.6) = 6.4 > 5!).
    // - "common" appears in body of entities 4..9 -> exact distinct DF = 5.
    // - Entity 0 also has a clean single-field comparison doc? Better: put "rare" in BOTH
    //   fields of 0..3, ONLY in title of 3 -> wait: let's test the exact 10-doc corpus!
    //   Entities 0..3: title="rare", body="rare" (3 docs)
    //   Entity 3: title="rare", body="filler" (1 doc -> total distinct DF(rare) = 4;
    //             title df = 4, body df = 3 -> independence est = 10*(1-0.6*0.7) = 5.8 > 5!)
    //   Entities 4..9: title="filler", body="common" (5 docs -> exact distinct DF(common) = 5)
    //   Entity 9: title="filler", body="filler"
    for i in 0..3 {
        idx.upsert_entity(
            EntityDocument::new(EntityId::new(format!("ex:r{i}")))
                .with_field("title", "rare")
                .with_field("body", "rare"),
        )
        .unwrap();
    }
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:r_single"))
            .with_field("title", "rare")
            .with_field("body", "filler"),
    )
    .unwrap();
    for i in 0..5 {
        idx.upsert_entity(
            EntityDocument::new(EntityId::new(format!("ex:c{i}")))
                .with_field("title", "filler")
                .with_field("body", "common"),
        )
        .unwrap();
    }
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:noise"))
            .with_field("title", "filler")
            .with_field("body", "filler"),
    )
    .unwrap();
    idx.commit().unwrap();

    // `ex:r_single` has pseudo_tf = 1.0 for "rare" (DF = 4);
    // `ex:c0` has pseudo_tf = 1.0 for "common" (DF = 5).
    // With exact distinct-entity DF, `rare` MUST outscore `common`!
    let rare_hits = idx.search("rare", &EntitySearchOptions::new()).unwrap();
    let common_hits = idx.search("common", &EntitySearchOptions::new()).unwrap();

    let rare_single_score = rare_hits
        .iter()
        .find(|h| h.id.subject == "ex:r_single")
        .unwrap()
        .score;
    let common_score = common_hits[0].score;
    assert!(
        rare_single_score > common_score,
        "rarer term (df=4, score={rare_single_score}) must outscore more common term (df=5, score={common_score})"
    );
}

/// P2 #2: Multi-token exact, sloppy, and prefix phrases honor BM25F `k1`, `b_f`, and
/// single cross-field saturation.
#[test]
fn bm25f_multi_token_phrases_honor_k1_b_and_cross_field_saturation() {
    // 1. With k1=0, b=0: length normalization and TF saturation are disabled across all
    //    multi-token phrase modes (exact, sloppy, prefix), and matching two fields gives
    //    ONE saturated score rather than summing two per-field BM25 scores.
    let cfg_flat = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(3.0),
        EntityFieldConfig::new("body", ["ex:body"]).with_boost(1.0),
    ])
    .with_bm25f(Bm25fParams { k1: 0.0, b: 0.0 });
    let mut idx_flat = EntityIndex::in_ram_with_budget(cfg_flat, test_budget()).unwrap();
    idx_flat
        .upsert_entity(
            EntityDocument::new(EntityId::new("ex:both"))
                .with_field("title", "quick brown fox")
                .with_field("body", "quick brown fox"),
        )
        .unwrap();
    idx_flat
        .upsert_entity(
            EntityDocument::new(EntityId::new("ex:short_title"))
                .with_field("title", "quick brown")
                .with_field("body", "unrelated text"),
        )
        .unwrap();
    idx_flat
        .upsert_entity(
            EntityDocument::new(EntityId::new("ex:long_body"))
                .with_field("title", "unrelated")
                .with_field(
                    "body",
                    "quick brown alpha beta gamma delta epsilon zeta eta theta",
                ),
        )
        .unwrap();
    idx_flat.commit().unwrap();

    for phrase_q in [r#""quick brown""#, r#""brown quick"~2"#, r#""quick bro"*"#] {
        let hits = idx_flat
            .search(phrase_q, &EntitySearchOptions::new())
            .unwrap();
        assert_eq!(hits.len(), 3, "query {phrase_q}");
        assert!(
            (hits[0].score - hits[1].score).abs() < 1e-5
                && (hits[1].score - hits[2].score).abs() < 1e-5,
            "k1=0,b=0 must equalize scores for {phrase_q}: {hits:?}"
        );
    }

    // 2. With k1=1.2, b=0.75: higher-boost field outranks lower-boost field, and
    //    matching in both fields saturates sub-additively under a single k1!
    let cfg_bm25f = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(3.0),
        EntityFieldConfig::new("body", ["ex:body"]).with_boost(1.0),
    ])
    .with_bm25f(Bm25fParams { k1: 1.2, b: 0.75 });
    let mut idx = EntityIndex::in_ram_with_budget(cfg_bm25f, test_budget()).unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:both"))
            .with_field("title", "quick brown")
            .with_field("body", "quick brown"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:title_only"))
            .with_field("title", "quick brown")
            .with_field("body", "other words"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:body_only"))
            .with_field("title", "other words")
            .with_field("body", "quick brown"),
    )
    .unwrap();
    idx.commit().unwrap();

    for phrase_q in [r#""quick brown""#, r#""brown quick"~2"#, r#""quick bro"*"#] {
        let hits = idx.search(phrase_q, &EntitySearchOptions::new()).unwrap();
        assert_eq!(
            subjects(&hits),
            vec!["ex:both", "ex:title_only", "ex:body_only"],
            "query {phrase_q}"
        );
        let (s_both, s_title, s_body) = (hits[0].score, hits[1].score, hits[2].score);
        assert!(s_title > s_body, "query {phrase_q}");
        assert!(s_both > s_title, "query {phrase_q}");
        assert!(
            s_both < s_title + s_body,
            "phrase query {phrase_q} must saturate across fields: {s_both} < {s_title} + {s_body}"
        );
    }
}

/// P1 #3: Fully open ranges (`[* TO *]`, `{* TO *}`, `field:[* TO *]`) never panic.
#[test]
fn fully_open_ranges_never_panic_qualified_and_unqualified() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]),
        EntityFieldConfig::new("tag", ["ex:tag"]),
    ]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:e1"))
            .with_field("title", "Alpha")
            .with_field("tag", "tagged"),
    )
    .unwrap();
    idx.upsert_entity(EntityDocument::new(EntityId::new("ex:e2")).with_field("title", "Beta"))
        .unwrap();
    idx.commit().unwrap();

    for q in ["[* TO *]", "{* TO *}"] {
        let hits = idx.search(q, &EntitySearchOptions::new()).unwrap();
        assert_eq!(subjects(&hits), vec!["ex:e1", "ex:e2"], "query {q}");
    }
    for q in ["tag:[* TO *]", "tag:{* TO *}"] {
        let hits = idx.search(q, &EntitySearchOptions::new()).unwrap();
        assert_eq!(subjects(&hits), vec!["ex:e1"], "query {q}");
    }

    // Single-field `lucene::parse` must also handle `[* TO *]` without panicking
    let searcher = idx.index().reader().unwrap().searcher();
    let title_field = idx.index().schema().get_field("ef_title").unwrap();
    let parsed = sparkles_text::lucene::parse("[* TO *]", &searcher, title_field, None).unwrap();
    let count = searcher
        .search(&parsed.query, &tantivy::collector::Count)
        .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn field_scoped_queries_and_explicit_field_filter() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(2.0),
        EntityFieldConfig::new("body", ["ex:body"]).with_boost(1.0),
        EntityFieldConfig::new("tag", ["ex:tag"]).with_boost(1.5),
    ]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:e1"))
            .with_field("title", "Quick Brown Fox")
            .with_field("body", "Forest wildlife guide")
            .with_field("tag", "animals"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:e2"))
            .with_field("title", "Urban Guide")
            .with_field("body", "The quick brown fox jumps over the lazy dog"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:e3"))
            .with_field("title", "Brown Bears")
            .with_field("body", "Mountain wildlife and rivers")
            .with_field("tag", "nature"),
    )
    .unwrap();
    idx.commit().unwrap();

    assert_eq!(
        subjects(
            &idx.search(r#"title:"brown fox""#, &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:e1"]
    );
    assert_eq!(
        subjects(
            &idx.search(r#"body:"fox brown"~2"#, &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:e2"]
    );
    assert_eq!(
        subjects(
            &idx.search("title:bro*", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:e1", "ex:e3"]
    );
    assert_eq!(
        subjects(
            &idx.search("title:fok~1", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:e1"]
    );
    assert_eq!(
        subjects(
            &idx.search("body:/mount.*/", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:e3"]
    );
    assert_eq!(
        subjects(
            &idx.search("tag:[a TO c]", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:e1"]
    );
    assert_eq!(
        subjects(&idx.search("tag:*", &EntitySearchOptions::new()).unwrap()),
        vec!["ex:e1", "ex:e3"]
    );
    assert_eq!(
        subjects(
            &idx.search(
                "title:(brown AND (fox OR bears)) AND -body:mountain",
                &EntitySearchOptions::new(),
            )
            .unwrap()
        ),
        vec!["ex:e1"]
    );
    assert!(matches!(
        idx.search("nonexistent:fox", &EntitySearchOptions::new()),
        Err(EntityError::QueryParse(_))
    ));

    let opts_title = EntitySearchOptions::new().with_fields(["title"]);
    assert_eq!(
        subjects(&idx.search("fox", &opts_title).unwrap()),
        vec!["ex:e1"]
    );
    assert!(matches!(
        idx.search("body:fox", &opts_title),
        Err(EntityError::QueryParse(_))
    ));

    let bad_opts = EntitySearchOptions::new().with_fields(["no_such_field"]);
    assert!(matches!(
        idx.search("fox", &bad_opts),
        Err(EntityError::UnknownField { .. })
    ));
}

#[test]
fn graph_and_subject_filters_preserve_bm25f_scores() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(2.0),
        EntityFieldConfig::new("body", ["ex:body"]).with_boost(1.0),
    ]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();

    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:item"))
            .with_field("title", "Quokka")
            .with_field("body", "Default graph entry"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::in_graph("ex:item", "ex:g1"))
            .with_field("title", "Quokka")
            .with_field("body", "Named graph g1 entry"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::in_graph("ex:other", "ex:g2"))
            .with_field("title", "Quokka")
            .with_field("body", "Named graph g2 entry"),
    )
    .unwrap();
    idx.commit().unwrap();

    let all = idx.search("quokka", &EntitySearchOptions::new()).unwrap();
    assert_eq!(all.len(), 3);

    let default_only = idx
        .search(
            "quokka",
            &EntitySearchOptions::new().with_graph(GraphFilter::Default),
        )
        .unwrap();
    assert_eq!(default_only.len(), 1);
    assert_eq!(default_only[0].id.graph, DEFAULT_GRAPH_IRI);

    let named_only = idx
        .search(
            "quokka",
            &EntitySearchOptions::new().with_graph(GraphFilter::NamedOnly),
        )
        .unwrap();
    assert_eq!(named_only.len(), 2);

    let g1_only = idx
        .search(
            "quokka",
            &EntitySearchOptions::new().with_graph(GraphFilter::Only(vec!["ex:g1".into()])),
        )
        .unwrap();
    assert_eq!(g1_only.len(), 1);
    let unfiltered_score = all
        .iter()
        .find(|h| h.id == EntityId::in_graph("ex:item", "ex:g1"))
        .unwrap()
        .score;
    assert!((g1_only[0].score - unfiltered_score).abs() < 1e-6);

    let subj_only = idx
        .search(
            "quokka",
            &EntitySearchOptions::new().with_subject("ex:other"),
        )
        .unwrap();
    assert_eq!(subj_only.len(), 1);
    assert_eq!(subj_only[0].id, EntityId::in_graph("ex:other", "ex:g2"));
}

#[test]
fn incremental_single_field_updates_deletes_and_rollback() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["rdfs:label"]).with_boost(2.0),
        EntityFieldConfig::new("title_en", ["rdfs:label"])
            .with_analyzer(Analyzer::EnglishLucene)
            .with_boost(2.0),
        EntityFieldConfig::new("body", ["schema:description"]).with_boost(1.0),
        EntityFieldConfig::new("tags", ["ex:tag"]).with_boost(1.0),
    ]);

    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    let id = EntityId::new("ex:book1");

    idx.upsert_entity(
        EntityDocument::new(id.clone())
            .with_field("title", "Original Title")
            .with_field("body", "Deep dive into memory safety and ownership")
            .with_field("tags", "rust"),
    )
    .unwrap();
    idx.add_field_value(&id, "tags", "systems").unwrap();
    idx.commit().unwrap();

    idx.set_field(&id, "title", vec!["Revised Edition".into()])
        .unwrap();
    idx.commit().unwrap();

    assert!(
        idx.search("title:original", &EntitySearchOptions::new())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        subjects(
            &idx.search("title:revised", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:book1"]
    );
    assert_eq!(
        subjects(
            &idx.search("body:ownership", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:book1"]
    );
    assert_eq!(
        subjects(
            &idx.search("tags:rust AND tags:systems", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:book1"]
    );

    assert!(idx.remove_field_value(&id, "tags", "rust").unwrap());
    assert!(!idx.remove_field_value(&id, "tags", "missing").unwrap());
    idx.commit().unwrap();
    assert!(
        idx.search("tags:rust", &EntitySearchOptions::new())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        subjects(
            &idx.search("tags:systems", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:book1"]
    );

    assert!(
        idx.add_predicate_value(&id, "rdfs:label", "Running Concurrently")
            .unwrap()
    );
    assert!(
        !idx.add_predicate_value(&id, "ex:unmapped", "ignored")
            .unwrap()
    );
    idx.commit().unwrap();
    assert_eq!(
        subjects(
            &idx.search("title_en:run", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:book1"]
    );
    assert!(
        idx.remove_predicate_value(&id, "rdfs:label", "Running Concurrently")
            .unwrap()
    );
    idx.commit().unwrap();
    assert!(
        idx.search("title_en:run", &EntitySearchOptions::new())
            .unwrap()
            .is_empty()
    );

    idx.set_field(&id, "body", vec!["Temporary text".into()])
        .unwrap();
    idx.rollback().unwrap();
    assert!(
        idx.search("body:temporary", &EntitySearchOptions::new())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        subjects(
            &idx.search("body:ownership", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:book1"]
    );

    assert!(idx.delete_field(&id, "title").unwrap());
    assert!(idx.delete_field(&id, "tags").unwrap());
    idx.commit().unwrap();
    assert_eq!(idx.num_entities().unwrap(), 1);
    assert!(idx.delete_field(&id, "body").unwrap());
    idx.commit().unwrap();
    assert_eq!(idx.num_entities().unwrap(), 0);
    assert!(idx.get_entity(&id).unwrap().is_none());

    idx.upsert_entity(
        EntityDocument::new(id.clone())
            .with_field("title", "Old Title")
            .with_field("body", "Old Body"),
    )
    .unwrap();
    idx.commit().unwrap();

    idx.delete_entity(&id).unwrap();
    idx.set_field(&id, "title", vec!["Fresh Title".into()])
        .unwrap();
    idx.commit().unwrap();
    assert_eq!(
        subjects(
            &idx.search("title:fresh", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:book1"]
    );
    assert!(
        idx.search("body:old", &EntitySearchOptions::new())
            .unwrap()
            .is_empty()
    );
}

/// P1 #1: Mixing streamed and incremental writes is rejected before mutating in both
/// orders, covering existing entities, new entities, streamed deletion, and empty or
/// failing streams.
#[test]
fn rejects_mixed_streamed_and_incremental_writes_in_both_orders() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("label", ["rdfs:label"]),
        EntityFieldConfig::new("body", ["schema:description"]),
    ]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    let e1 = EntityId::new("ex:e1");
    let e_new = EntityId::new("ex:new");

    // Seed committed entity with label "old"
    idx.upsert_entity(EntityDocument::new(e1.clone()).with_field("label", "old"))
        .unwrap();
    idx.commit().unwrap();

    // Order A: stream replacement ("new") + new entity -> incremental set_field/get_entity rejected
    idx.index_entities_streaming([
        EntityDocument::new(e1.clone()).with_field("label", "new"),
        EntityDocument::new(e_new.clone()).with_field("label", "brand"),
    ])
    .unwrap();
    assert!(matches!(
        idx.set_field(&e1, "body", vec!["extra".into()]),
        Err(EntityError::InvalidState(_))
    ));
    assert!(matches!(
        idx.set_field(&e_new, "body", vec!["extra".into()]),
        Err(EntityError::InvalidState(_))
    ));
    assert!(matches!(
        idx.get_entity(&e1),
        Err(EntityError::InvalidState(_))
    ));

    // Commit streamed writes, then incremental mutation preserves streamed labels
    idx.commit().unwrap();
    idx.set_field(&e1, "body", vec!["extra".into()]).unwrap();
    idx.set_field(&e_new, "body", vec!["extra".into()]).unwrap();
    idx.commit().unwrap();
    assert_eq!(
        subjects(
            &idx.search("label:new AND body:extra", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:e1"]
    );
    assert_eq!(
        subjects(
            &idx.search("label:brand AND body:extra", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:new"]
    );

    // Streamed deletion of committed entity -> incremental mutation rejected until commit
    idx.index_entities_streaming([EntityDocument::new(e1.clone())])
        .unwrap();
    assert!(matches!(
        idx.set_field(&e1, "body", vec!["resurrect".into()]),
        Err(EntityError::InvalidState(_))
    ));
    idx.commit().unwrap();
    assert!(idx.get_entity(&e1).unwrap().is_none());

    // Order B: staged incremental update -> empty OR non-empty stream rejected WITHOUT draining staging
    idx.set_field(&e_new, "label", vec!["staged_label".into()])
        .unwrap();
    assert!(matches!(
        idx.index_entities_streaming(std::iter::empty()),
        Err(EntityError::InvalidState(_))
    ));
    assert!(matches!(
        idx.index_entities_streaming([EntityDocument::new(e1.clone()).with_field("label", "x")]),
        Err(EntityError::InvalidState(_))
    ));
    // Staged update is still intact and composes with another field update!
    idx.set_field(&e_new, "body", vec!["staged_body".into()])
        .unwrap();
    idx.commit().unwrap();
    assert_eq!(
        subjects(
            &idx.search(
                "label:staged_label AND body:staged_body",
                &EntitySearchOptions::new()
            )
            .unwrap()
        ),
        vec!["ex:new"]
    );

    // Empty stream when staging is clean leaves index in clean incremental-ready state
    assert_eq!(idx.index_entities_streaming(std::iter::empty()).unwrap(), 0);
    idx.set_field(&e_new, "body", vec!["after_empty_stream".into()])
        .unwrap();
    idx.commit().unwrap();

    // Failing stream (valid doc followed by unknown field) blocks incremental until rollback
    let err = idx.index_entities_streaming([
        EntityDocument::new(e1.clone()).with_field("label", "partial"),
        EntityDocument::new(EntityId::new("ex:bad")).with_field("no_such_field", "boom"),
    ]);
    assert!(matches!(err, Err(EntityError::UnknownField { .. })));
    assert!(matches!(
        idx.set_field(&e1, "body", vec!["x".into()]),
        Err(EntityError::InvalidState(_))
    ));
    idx.rollback().unwrap();
    assert!(idx.get_entity(&e1).unwrap().is_none());
}

/// P1 #2: Truncated literals sharing a prefix and empty string literals remain losslessly
/// removable before commit, after commit, and after persistent reopen.
#[test]
fn lossless_removal_of_truncated_overlapping_and_empty_literals() {
    let dir = TempDir::new("lossless-literals");
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["rdfs:label"]),
        EntityFieldConfig::new("note", ["rdfs:comment"]),
    ])
    .with_max_text_bytes(5);

    let e1 = EntityId::new("ex:overlap");
    let e_empty = EntityId::new("ex:empty_only");

    // 1. Before commit: add two overlapping literals > 5 bytes and an empty string
    {
        let mut idx = EntityIndex::create_with_budget(dir.path(), cfg, test_budget()).unwrap();
        idx.add_field_value(&e1, "title", "quokka_alpha").unwrap();
        idx.add_field_value(&e1, "title", "quokka_beta").unwrap();
        idx.add_field_value(&e1, "title", "quokka_gamma").unwrap();
        idx.add_field_value(&e1, "title", "").unwrap();
        // Remove one before commit using full literal
        assert!(
            idx.remove_field_value(&e1, "title", "quokka_gamma")
                .unwrap()
        );
        assert!(!idx.remove_field_value(&e1, "title", "quokk").unwrap());

        // Entity containing only an empty literal
        idx.add_field_value(&e_empty, "note", "").unwrap();
        idx.commit().unwrap();

        // 2. After commit (same handle): truncated form fails, exact original literal succeeds
        assert!(!idx.remove_field_value(&e1, "title", "quokk").unwrap());
        assert!(
            idx.remove_field_value(&e1, "title", "quokka_alpha")
                .unwrap()
        );
        idx.commit().unwrap();

        let stored = idx.get_entity(&e1).unwrap().unwrap();
        assert_eq!(stored.fields["title"], vec!["quokka_beta", ""]);
        // Search still uses truncated 5-byte analyzed token "quokk"
        assert_eq!(
            subjects(
                &idx.search("title:quokk", &EntitySearchOptions::new())
                    .unwrap()
            ),
            vec!["ex:overlap"]
        );
    }

    // 3. After persistent reopen: exact original literals & empty strings remain removable
    {
        let mut idx = EntityIndex::open_with_budget(dir.path(), test_budget()).unwrap();
        let stored = idx.get_entity(&e1).unwrap().unwrap();
        assert_eq!(stored.fields["title"], vec!["quokka_beta", ""]);

        assert!(idx.remove_field_value(&e1, "title", "").unwrap());
        assert!(idx.remove_field_value(&e1, "title", "quokka_beta").unwrap());

        let empty_doc = idx.get_entity(&e_empty).unwrap().unwrap();
        assert_eq!(empty_doc.fields["note"], vec![""]);
        assert!(idx.remove_field_value(&e_empty, "note", "").unwrap());

        idx.commit().unwrap();
        assert!(idx.get_entity(&e1).unwrap().is_none());
        assert!(idx.get_entity(&e_empty).unwrap().is_none());
        assert_eq!(idx.num_entities().unwrap(), 0);
    }
}

/// P1 #4: Concurrent creators cannot clobber a committed index, and a failed init leaves
/// the directory clean for retry.
#[test]
fn concurrent_create_no_clobber_and_existing_dir_refusal() {
    let dir = TempDir::new("concurrent-create");
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let mut handles = Vec::new();
    for t in 0..8 {
        let p = dir.path().to_path_buf();
        let c = cfg.clone();
        let b = barrier.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            match EntityIndex::create_with_budget(&p, c, test_budget()) {
                Ok(mut idx) => {
                    idx.upsert_entity(
                        EntityDocument::new(EntityId::new(format!("ex:winner-{t}")))
                            .with_field("title", "preserved data"),
                    )
                    .unwrap();
                    idx.commit().unwrap();
                    Some(t)
                }
                Err(_) => None,
            }
        }));
    }

    let winners: Vec<usize> = handles
        .into_iter()
        .filter_map(|h| h.join().unwrap())
        .collect();
    assert_eq!(winners.len(), 1, "exactly one concurrent creator must win");

    // Reopening must see the winner's committed document intact
    let idx = EntityIndex::open_read_only(dir.path()).unwrap();
    assert_eq!(idx.num_entities().unwrap(), 1);
    let hits = idx
        .search("preserved", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id.subject, format!("ex:winner-{}", winners[0]));
    drop(idx);

    // Late create on the already-initialized directory must fail without clobbering
    assert!(EntityIndex::create_with_budget(dir.path(), cfg, test_budget()).is_err());
    let idx2 = EntityIndex::open_read_only(dir.path()).unwrap();
    assert_eq!(idx2.num_entities().unwrap(), 1);
}

#[test]
fn persistence_reload_round_trip_and_post_reopen_incremental_update() {
    let dir = TempDir::new("persist-v3");
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["rdfs:label"])
            .with_analyzer(Analyzer::EnglishLucene)
            .with_boost(3.0)
            .with_b(0.6),
        EntityFieldConfig::new("body", ["schema:description"]).with_boost(1.0),
    ])
    .with_bm25f(Bm25fParams { k1: 1.4, b: 0.7 });

    let e1 = EntityId::new("ex:doc1");
    let e2 = EntityId::new("ex:doc2");

    {
        let mut idx =
            EntityIndex::create_with_budget(dir.path(), cfg.clone(), test_budget()).unwrap();
        assert_eq!(idx.format_version(), ENTITY_FORMAT_VERSION);
        idx.upsert_entity(
            EntityDocument::new(e1.clone())
                .with_field("title", "Running Streams")
                .with_field("body", "Persistent multi-field entity storage"),
        )
        .unwrap();
        idx.upsert_entity(
            EntityDocument::new(e2.clone())
                .with_field("title", "Archive")
                .with_field("body", "Running streams in body only"),
        )
        .unwrap();
        idx.commit().unwrap();
    }

    {
        let mut idx = EntityIndex::open_with_budget(dir.path(), test_budget()).unwrap();
        assert_eq!(idx.format_version(), ENTITY_FORMAT_VERSION);
        assert!(!idx.is_read_only());
        assert_eq!(idx.config(), &cfg);
        assert_eq!(idx.num_entities().unwrap(), 2);

        let hits = idx
            .search("run", &EntitySearchOptions::new().with_include_fields(true))
            .unwrap();
        assert_eq!(subjects(&hits), vec!["ex:doc1"]);
        assert_eq!(
            hits[0].fields.as_ref().unwrap()["body"],
            vec!["Persistent multi-field entity storage"]
        );

        idx.set_field(&e1, "title", vec!["Fast Streaming Engine".into()])
            .unwrap();
        idx.commit().unwrap();
    }

    {
        let idx = EntityIndex::open_read_only(dir.path()).unwrap();
        assert!(idx.is_read_only());
        assert_eq!(idx.format_version(), ENTITY_FORMAT_VERSION);

        let hits = idx
            .search(
                "title:stream AND body:persistent",
                &EntitySearchOptions::new(),
            )
            .unwrap();
        assert_eq!(subjects(&hits), vec!["ex:doc1"]);
        assert!(
            idx.search("title:run", &EntitySearchOptions::new())
                .unwrap()
                .is_empty()
        );
    }
}

/// P2 #8 + format versioning: refuses unknown versions, out-of-range JSON integers
/// (`4294967296`), malformed payloads, missing v3 payloads, and corrupt manifests.
#[test]
fn refuses_unknown_format_versions_and_malformed_commit_payloads() {
    let dir = TempDir::new("unknown-ver");
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);
    {
        let mut idx = EntityIndex::create_with_budget(dir.path(), cfg, test_budget()).unwrap();
        idx.upsert_entity(EntityDocument::new(EntityId::new("ex:a")).with_field("title", "hello"))
            .unwrap();
        idx.commit().unwrap();
    }

    let meta_path = dir.path().join(META_FILE_NAME);
    let original_meta = std::fs::read(&meta_path).unwrap();
    let tantivy_meta_path = dir.path().join("meta.json");
    let original_tantivy_meta = std::fs::read_to_string(&tantivy_meta_path).unwrap();

    // 1. Out-of-range JSON integer 4294967296 in Tantivy commit payload on valid v3 index
    let wide_payload = original_tantivy_meta.replace(r#"\"format\":3"#, r#"\"format\":4294967296"#);
    assert_ne!(wide_payload, original_tantivy_meta);
    std::fs::write(&tantivy_meta_path, &wide_payload).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::UnsupportedFormatVersion {
            found: 4_294_967_296,
            ..
        })
    ));

    // 2. Malformed non-integer format value in commit payload must NOT fail open
    let bad_payload = original_tantivy_meta.replace(r#"\"format\":3"#, r#"\"format\":\"3\""#);
    std::fs::write(&tantivy_meta_path, &bad_payload).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::CorruptMetadata(_))
    ));

    // 3. Missing `format` field in commit payload on v3 index must fail closed
    let missing_fmt = original_tantivy_meta.replace(r#"\"format\":3,"#, "");
    std::fs::write(&tantivy_meta_path, &missing_fmt).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::CorruptMetadata(_))
    ));

    // Restore valid Tantivy meta.json and test entity.meta failures
    std::fs::write(&tantivy_meta_path, &original_tantivy_meta).unwrap();

    let mut future_meta = original_meta.clone();
    future_meta[8..12].copy_from_slice(&99u32.to_le_bytes());
    std::fs::write(&meta_path, &future_meta).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::UnsupportedFormatVersion { found: 99, .. })
    ));

    let mut zero_meta = original_meta.clone();
    zero_meta[8..12].copy_from_slice(&0u32.to_le_bytes());
    std::fs::write(&meta_path, &zero_meta).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::UnsupportedFormatVersion { found: 0, .. })
    ));

    let mut corrupt = original_meta.clone();
    corrupt[14] ^= 0xAA;
    std::fs::write(&meta_path, &corrupt).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::CorruptMetadata(_))
    ));

    std::fs::remove_file(&meta_path).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::CorruptMetadata(_))
    ));
}

/// P2 #7: Backward compatibility with real Sparkles v1 & v2 term-key encodings
/// (`<iri`, binary 9-byte blank nodes with non-UTF-8 bytes, multi-literal quad granularity).
#[test]
fn backward_compatible_with_legacy_single_field_v1_and_v2_real_term_keys() {
    use tantivy::schema::{
        BytesOptions, FAST, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing,
        TextOptions,
    };

    // --- Legacy Format Version 1 (stored `s`, `g`) with real Sparkles `<iri` keys ---
    let dir_v1 = TempDir::new("legacy-v1");
    {
        let mut sb = Schema::builder();
        let s = sb.add_bytes_field("s", BytesOptions::default().set_indexed().set_stored());
        let g = sb.add_text_field("g", STRING | STORED);
        let text = sb.add_text_field(
            "text",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("sparkles_standard")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        );
        let index = tantivy::Index::create_in_dir(dir_v1.path(), sb.build()).unwrap();
        index
            .tokenizers()
            .register("sparkles_standard", standard_analyzer());
        let mut writer: tantivy::IndexWriter = index
            .writer_with_num_threads(1, MIN_WRITER_HEAP_BYTES)
            .unwrap();

        let mut d1 = tantivy::TantivyDocument::default();
        d1.add_bytes(s, b"<http://example.org/b1");
        d1.add_text(g, DEFAULT_GRAPH_IRI);
        d1.add_text(text, "The Quick Brown Fox");
        writer.add_document(d1).unwrap();

        let mut d2 = tantivy::TantivyDocument::default();
        d2.add_bytes(s, b"<http://example.org/b2");
        d2.add_text(g, "http://example.org/g1");
        d2.add_text(text, "Brown Bears");
        writer.add_document(d2).unwrap();

        let mut prepared = writer.prepare_commit().unwrap();
        prepared.set_payload(r#"{"format":1,"seq":10,"epoch":1}"#);
        prepared.commit().unwrap();
    }

    let mut idx_v1 = EntityIndex::open(dir_v1.path()).unwrap();
    assert_eq!(idx_v1.format_version(), LEGACY_FORMAT_VERSION_V1);
    assert!(idx_v1.is_read_only());

    let hits = idx_v1.search("brown", &EntitySearchOptions::new()).unwrap();
    assert_eq!(
        subjects(&hits),
        vec!["http://example.org/b2", "http://example.org/b1"]
    );
    // Subject filter round-trips plain IRI against stored `<iri` bytes
    let filtered = idx_v1
        .search(
            "brown",
            &EntitySearchOptions::new().with_subject("http://example.org/b1"),
        )
        .unwrap();
    assert_eq!(subjects(&filtered), vec!["http://example.org/b1"]);
    assert!(matches!(
        idx_v1.delete_entity(&EntityId::new("http://example.org/b1")),
        Err(EntityError::ReadOnlyFormat { version: 1 })
    ));

    // --- Legacy Format Version 2 (fast `s`, `g`) with `<iri`, binary blank nodes, and
    //     multiple matching literals for one (subject, graph) ---
    let dir_v2 = TempDir::new("legacy-v2");
    let bn1 = [b'_', 0xFF, 0xFE, 0x00, 0x01, 0x80, 0x81, 0x82, 0x83];
    let bn2 = [b'_', 0xFF, 0xFD, 0x00, 0x01, 0x80, 0x81, 0x82, 0x83];
    {
        let mut sb = Schema::builder();
        let s = sb.add_bytes_field("s", BytesOptions::default().set_indexed().set_fast());
        let g = sb.add_text_field("g", STRING | FAST);
        let text = sb.add_text_field(
            "text",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("sparkles_english-lucene")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        );
        let index = tantivy::Index::create_in_dir(dir_v2.path(), sb.build()).unwrap();
        index.tokenizers().register(
            "sparkles_english-lucene",
            sparkles_text::language_analyzer(Analyzer::EnglishLucene),
        );
        let mut writer: tantivy::IndexWriter = index
            .writer_with_num_threads(1, MIN_WRITER_HEAP_BYTES)
            .unwrap();

        // Two distinct matching quads for one IRI subject in the same graph
        for lit in ["Running fast in the rain", "Running slow on the trail"] {
            let mut d = tantivy::TantivyDocument::default();
            d.add_bytes(s, b"<http://example.org/runner");
            d.add_text(g, "http://example.org/g2");
            d.add_text(text, lit);
            writer.add_document(d).unwrap();
        }
        // Two distinct binary blank-node subjects containing invalid UTF-8 bytes
        for bn in [bn1, bn2] {
            let mut d = tantivy::TantivyDocument::default();
            d.add_bytes(s, &bn);
            d.add_text(g, DEFAULT_GRAPH_IRI);
            d.add_text(text, "Running blank node");
            writer.add_document(d).unwrap();
        }

        let mut prepared = writer.prepare_commit().unwrap();
        prepared.set_payload(r#"{"format":2,"seq":20,"epoch":2}"#);
        prepared.commit().unwrap();

        let meta_bytes = encode_meta(
            LEGACY_FORMAT_VERSION_V2,
            &EntityConfig::single_field(Some(Analyzer::EnglishLucene)),
        )
        .unwrap();
        std::fs::write(dir_v2.path().join(META_FILE_NAME), meta_bytes).unwrap();
    }

    let mut idx_v2 = EntityIndex::open(dir_v2.path()).unwrap();
    assert_eq!(idx_v2.format_version(), LEGACY_FORMAT_VERSION_V2);
    assert!(idx_v2.is_read_only());

    // Multi-literal granularity on legacy v2: both quads for `http://example.org/runner` match
    let named_hits = idx_v2
        .search(
            "run",
            &EntitySearchOptions::new()
                .with_graph(GraphFilter::NamedOnly)
                .with_subject("http://example.org/runner"),
        )
        .unwrap();
    assert_eq!(named_hits.len(), 2);
    assert!(
        named_hits
            .iter()
            .all(|h| h.id.subject == "http://example.org/runner"
                && h.id.graph == "http://example.org/g2")
    );

    // Distinct binary blank-node keys decode cleanly without lossy UTF-8 collapse and
    // round-trip through `with_subject`
    let bn_hits = idx_v2
        .search(
            "run",
            &EntitySearchOptions::new().with_graph(GraphFilter::Default),
        )
        .unwrap();
    assert_eq!(bn_hits.len(), 2);
    assert_ne!(bn_hits[0].id.subject, bn_hits[1].id.subject);
    assert!(subjects(&bn_hits).contains(&"_:bfffe000180818283"));
    assert!(subjects(&bn_hits).contains(&"_:bfffd000180818283"));

    let bn1_filtered = idx_v2
        .search(
            "run",
            &EntitySearchOptions::new().with_subject("_:bfffe000180818283"),
        )
        .unwrap();
    assert_eq!(subjects(&bn1_filtered), vec!["_:bfffe000180818283"]);

    assert!(matches!(
        idx_v2.set_field(&EntityId::new("http://example.org/runner"), "text", vec![]),
        Err(EntityError::ReadOnlyFormat { version: 2 })
    ));
}

/// P2 #4: Bounded top-k orders ties by `EntityId` across the cutoff and across segments.
#[test]
fn top_k_tie_boundary_orders_by_entity_id_not_doc_address() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();

    // Stream z, m, a (reverse ID order) into one segment with identical fields/scores
    idx.index_entities_streaming([
        EntityDocument::new(EntityId::new("ex:z")).with_field("title", "quokka"),
        EntityDocument::new(EntityId::new("ex:m")).with_field("title", "quokka"),
        EntityDocument::new(EntityId::new("ex:a")).with_field("title", "quokka"),
    ])
    .unwrap();
    idx.commit().unwrap();

    // Also add a second segment with an even smaller ID `ex:0`
    idx.index_entities_streaming([
        EntityDocument::new(EntityId::new("ex:0")).with_field("title", "quokka")
    ])
    .unwrap();
    idx.commit().unwrap();

    let all = idx.search("quokka", &EntitySearchOptions::new()).unwrap();
    assert_eq!(subjects(&all), vec!["ex:0", "ex:a", "ex:m", "ex:z"]);

    let top1 = idx
        .search("quokka", &EntitySearchOptions::new().with_limit(1))
        .unwrap();
    assert_eq!(subjects(&top1), vec!["ex:0"]);

    let top2 = idx
        .search("quokka", &EntitySearchOptions::new().with_limit(2))
        .unwrap();
    assert_eq!(subjects(&top2), vec!["ex:0", "ex:a"]);
}

/// P2 #5 & #6: Pending delete bounds, multi-segment global hit budgets, extreme `limit`,
/// and broad automata queries.
#[test]
fn memory_budgets_streaming_deletes_multi_segment_caps_and_automata() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["rdfs:label"]).with_boost(2.0),
        EntityFieldConfig::new("body", ["schema:description"]).with_boost(1.0),
    ]);

    let tight_budget = EntityMemoryBudget {
        writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
        max_staging_bytes: 512,
        max_pending_deletes: 5,
        max_hits: 10,
    };
    let mut idx = EntityIndex::in_ram_with_budget(cfg, tight_budget).unwrap();

    // 1. Tight staging budget rejects oversized staged doc
    let big_payload = "word ".repeat(200);
    assert!(matches!(
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:huge")).with_field("body", big_payload)
        ),
        Err(EntityError::MemoryBudgetExceeded { .. })
    ));
    assert_eq!(idx.staging_bytes(), 0);

    // 2. Streaming brand-new unique entities across 3 separate segments queues 0 deletes!
    for seg in 0..3 {
        let batch = (0..8).map(move |i| {
            let n = seg * 8 + i;
            EntityDocument::new(EntityId::new(format!("ex:e{n:03}")))
                .with_field("title", format!("alpha entity {n}"))
                .with_field("body", format!("common term document {n}"))
        });
        assert_eq!(idx.index_entities_streaming(batch).unwrap(), 8);
        assert_eq!(idx.staging_bytes(), 0);
        assert_eq!(
            idx.pending_deletes(),
            0,
            "brand-new unique streamed entities must not queue Tantivy deletes"
        );
        idx.commit().unwrap();
    }
    assert_eq!(idx.num_entities().unwrap(), 24);

    // 3. Streaming overwrites of existing committed entities enforces max_pending_deletes (5)
    let overwrites = (0..10).map(|i| {
        EntityDocument::new(EntityId::new(format!("ex:e{i:03}")))
            .with_field("title", format!("updated {i}"))
            .with_field("body", format!("common term document {i}"))
    });
    assert!(matches!(
        idx.index_entities_streaming(overwrites),
        Err(EntityError::MemoryBudgetExceeded { limit_bytes: 5, .. })
    ));
    assert_eq!(idx.pending_deletes(), 5);
    idx.rollback().unwrap();
    assert_eq!(idx.pending_deletes(), 0);

    // 4. Global hit cap across multiple segments (3 segments x 8 = 24 > max_hits = 10,
    //    even though each individual segment has 8 <= 10!)
    assert!(matches!(
        idx.search("common", &EntitySearchOptions::new()),
        Err(EntityError::HitLimitExceeded { limit: 10 })
    ));

    // Extreme caller-supplied `limit = usize::MAX` must NOT reserve `2 * k` or bypass max_hits
    assert!(matches!(
        idx.search("common", &EntitySearchOptions::new().with_limit(usize::MAX)),
        Err(EntityError::HitLimitExceeded { limit: 10 })
    ));
    let small_hits = idx
        .search(
            "common",
            &EntitySearchOptions::new()
                .with_max_hits(100)
                .with_limit(usize::MAX),
        )
        .unwrap();
    assert_eq!(small_hits.len(), 24);

    // 5. Broad wildcard / regex / range queries respect bounded top-k and streaming early stop
    for q in ["title:*a*", "body:/.*com.*/", "title:[a TO z]"] {
        let top3 = idx
            .search(q, &EntitySearchOptions::new().with_limit(3))
            .unwrap();
        assert_eq!(top3.len(), 3, "query {q}");

        let mut seen = 0usize;
        let emitted = idx
            .stream_matches(q, &EntitySearchOptions::new().with_max_hits(100), |hit| {
                assert!(hit.score > 0.0);
                seen += 1;
                Ok(seen < 4)
            })
            .unwrap();
        assert_eq!(emitted, 4, "early stop for {q}");
    }

    assert!(matches!(
        idx.stream_matches("common", &EntitySearchOptions::new(), |_| Ok(true)),
        Err(EntityError::HitLimitExceeded { limit: 10 })
    ));
}

/// P3 #1: Maximum legal `boost` and `k1` produce finite, properly ranked scores (no NaN/Inf).
#[test]
fn extreme_legal_bm25f_parameters_produce_finite_ranked_scores() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(MAX_FIELD_BOOST),
        EntityFieldConfig::new("body", ["ex:body"]).with_boost(MAX_FIELD_BOOST / 2.0),
    ])
    .with_bm25f(Bm25fParams {
        k1: MAX_BM25F_K1,
        b: 0.75,
    });

    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:hi"))
            .with_field("title", "quokka quokka quokka")
            .with_field("body", "quokka quokka"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:lo"))
            .with_field("title", "other words here")
            .with_field("body", "quokka other"),
    )
    .unwrap();
    idx.commit().unwrap();

    let hits = idx
        .search("quokka^1000", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&hits), vec!["ex:hi", "ex:lo"]);
    for hit in &hits {
        assert!(
            hit.score.is_finite() && hit.score > 0.0,
            "expected finite positive score, got {}",
            hit.score
        );
    }
    assert!(hits[0].score > hits[1].score);
}

#[test]
fn truncates_long_utf8_literals_on_char_boundary() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])])
        .with_max_text_bytes(10);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:utf8")).with_field("title", "café éééé tailword"),
    )
    .unwrap();
    idx.commit().unwrap();

    assert_eq!(
        subjects(&idx.search("cafe", &EntitySearchOptions::new()).unwrap()),
        vec!["ex:utf8"]
    );
    assert!(
        idx.search("tailword", &EntitySearchOptions::new())
            .unwrap()
            .is_empty()
    );
}

/// P1 #4 (retry after missing dictionary) & P2 #3 (dictionary fingerprint verification on reopen).
#[cfg(feature = "cjk-dict")]
#[test]
fn dictionary_init_retry_and_fingerprint_verification_on_reopen() {
    use sparkles_text::dict::{Layout, compile, dir, install, set_dir};
    use std::sync::Mutex;

    static DICT_LOCK: Mutex<()> = Mutex::new(());
    let _guard = DICT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev_dir = dir();

    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_dir(&self.0);
        }
    }
    let _restore = Restore(prev_dir);

    let dict_dir = TempDir::new("entity-dict-dir");
    let idx_dir = TempDir::new("entity-dict-idx");
    set_dir(dict_dir.path());

    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("zh", ["rdfs:label"]).with_analyzer(Analyzer::ZhDict),
    ]);

    // 1. Missing dictionary fails cleanly BEFORE creating Tantivy files, so retry works!
    assert!(EntityIndex::create_with_budget(idx_dir.path(), cfg.clone(), test_budget()).is_err());
    assert!(!idx_dir.path().join("meta.json").exists());
    assert!(!idx_dir.path().join(META_FILE_NAME).exists());

    // 2. Install dictionary v1 and retry create on the SAME directory -> succeeds!
    let src1 = dict_dir.path().join("src1.txt");
    std::fs::write(&src1, "研究 100\n生命 100\n").unwrap();
    let bytes1 = compile(&src1, Layout::Frequency).unwrap();
    install("zh-dict", &bytes1).unwrap();

    {
        let mut idx =
            EntityIndex::create_with_budget(idx_dir.path(), cfg.clone(), test_budget()).unwrap();
        assert!(idx.dictionaries().contains_key("zh-dict"));
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:zh1")).with_field("zh", "研究生命"),
        )
        .unwrap();
        idx.commit().unwrap();
    }

    // Reopen with unchanged dictionary v1 succeeds
    {
        let idx = EntityIndex::open_read_only(idx_dir.path()).unwrap();
        let hits = idx.search("zh:研究", &EntitySearchOptions::new()).unwrap();
        assert_eq!(subjects(&hits), vec!["ex:zh1"]);
    }

    // 3. Replace installed dictionary with v2 -> reopen refuses mixed analysis!
    let src2 = dict_dir.path().join("src2.txt");
    std::fs::write(&src2, "研究 100\n生命 100\n科学 500\n").unwrap();
    let bytes2 = compile(&src2, Layout::Frequency).unwrap();
    install("zh-dict", &bytes2).unwrap();

    assert!(matches!(
        EntityIndex::open(idx_dir.path()),
        Err(EntityError::DictionaryChanged { ref analyzer, .. }) if analyzer == "zh-dict"
    ));
}
