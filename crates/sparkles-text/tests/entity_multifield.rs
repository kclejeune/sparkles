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
        // Exclusive writer ownership is held immediately after create
        assert!(EntityIndex::open_with_budget(idx_dir.path(), test_budget()).is_err());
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

/// R2 P1 #1: Failed create (including late Tantivy failure with `writer_heap_bytes: usize::MAX`)
/// never deletes pre-existing sentinel files, leaves no blocking lock on interruption, and
/// allows clean retry.
#[test]
fn failed_init_preserves_sentinel_and_recovers_after_interruption() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);

    // 1. Pre-existing sentinel file & nested directory must NEVER be deleted on failed create
    let sentinel_dir = TempDir::new("sentinel-keep");
    let sentinel_file = sentinel_dir.path().join("sentinel.txt");
    let nested_dir = sentinel_dir.path().join("nested");
    std::fs::create_dir_all(&nested_dir).unwrap();
    let nested_file = nested_dir.join("keep.txt");
    std::fs::write(&sentinel_file, b"important user data").unwrap();
    std::fs::write(&nested_file, b"nested user data").unwrap();

    let bad_budget = EntityMemoryBudget {
        writer_heap_bytes: usize::MAX,
        ..test_budget()
    };
    assert!(EntityIndex::create_with_budget(sentinel_dir.path(), cfg.clone(), bad_budget).is_err());
    assert_eq!(
        std::fs::read(&sentinel_file).unwrap(),
        b"important user data"
    );
    assert_eq!(std::fs::read(&nested_file).unwrap(), b"nested user data");

    // 2. Late Tantivy writer failure (`usize::MAX` heap) on an empty dir cleans up its
    //    own staging dir, leaves target clean, and retry with a valid budget succeeds!
    let retry_dir = TempDir::new("retry-after-tantivy-err");
    assert!(EntityIndex::create_with_budget(retry_dir.path(), cfg.clone(), bad_budget).is_err());
    assert!(
        std::fs::read_dir(retry_dir.path())
            .unwrap()
            .next()
            .is_none()
    );

    // 3. Simulated abrupt exit leaving an orphaned sibling staging directory does not
    //    block subsequent create or open!
    let orphan_stage = retry_dir.path().parent().unwrap().join(format!(
        ".{}.init.999999.0",
        retry_dir.path().file_name().unwrap().to_str().unwrap()
    ));
    std::fs::create_dir_all(&orphan_stage).unwrap();
    std::fs::write(orphan_stage.join("meta.json"), b"partial").unwrap();

    {
        let mut idx =
            EntityIndex::create_with_budget(retry_dir.path(), cfg, test_budget()).unwrap();
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:ok")).with_field("title", "recovered"),
        )
        .unwrap();
        idx.commit().unwrap();
    }
    let reopened = EntityIndex::open_read_only(retry_dir.path()).unwrap();
    assert_eq!(
        subjects(
            &reopened
                .search("recovered", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:ok"]
    );
    let _ = std::fs::remove_dir_all(&orphan_stage);
}

/// R2 P2 #1: Live distinct-entity DF excludes deleted document versions when merges are
/// disabled, keeping rarity ordering invariant before and after merges.
#[test]
fn bm25f_live_df_ignores_deleted_versions_with_merges_disabled() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(1.0),
        EntityFieldConfig::new("note", ["ex:note"]).with_boost(1.0),
    ])
    .with_bm25f(Bm25fParams { k1: 0.0, b: 0.0 });

    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy))
        .unwrap();

    // 10 live entities: 4 match "quokka", 5 match "wombat", 1 matches "filler"
    for i in 0..4 {
        idx.upsert_entity(
            EntityDocument::new(EntityId::new(format!("ex:q{i}")))
                .with_field("title", "quokka")
                .with_field("note", "v1"),
        )
        .unwrap();
    }
    for i in 0..5 {
        idx.upsert_entity(
            EntityDocument::new(EntityId::new(format!("ex:w{i}")))
                .with_field("title", "wombat")
                .with_field("note", "v1"),
        )
        .unwrap();
    }
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:other"))
            .with_field("title", "filler")
            .with_field("note", "v1"),
    )
    .unwrap();
    idx.commit().unwrap();

    // Rewrite the 4 quokka entities without changing `title` (creating 4 deleted physical
    // quokka postings in segment 0 alongside 4 live postings in segment 1).
    for i in 0..4 {
        idx.set_field(
            &EntityId::new(format!("ex:q{i}")),
            "note",
            vec!["v2".into()],
        )
        .unwrap();
    }
    idx.commit().unwrap();

    // Live DF(quokka) = 4 < live DF(wombat) = 5 (physical counts are 8 vs 5).
    // With k1=0, quokka MUST still strictly outscore wombat!
    let hits = idx
        .search("title:quokka OR title:wombat", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(hits.len(), 9);
    let q_score = hits.iter().find(|h| h.id.subject == "ex:q0").unwrap().score;
    let w_score = hits.iter().find(|h| h.id.subject == "ex:w0").unwrap().score;
    assert!(
        q_score > w_score,
        "live DF(quokka)=4 (score={q_score}) must outscore live DF(wombat)=5 (score={w_score}) even with deleted postings"
    );
}

/// R2 P2 #2: Mixed-analyzer phrases where one field drops a stop word (1 token) and
/// another retains 2 tokens share one BM25F saturation.
#[test]
fn bm25f_mixed_analyzer_phrase_shares_single_saturation() {
    let cfg_flat = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(2.0), // standard: keeps "the"
        EntityFieldConfig::new("body", ["ex:body"])
            .with_analyzer(Analyzer::EnglishLucene) // drops "the"
            .with_boost(1.0),
    ])
    .with_bm25f(Bm25fParams { k1: 0.0, b: 0.0 });

    let mut idx = EntityIndex::in_ram_with_budget(cfg_flat, test_budget()).unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:title_only"))
            .with_field("title", "the quick brown")
            .with_field("body", "unrelated words"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:both"))
            .with_field("title", "the quick brown")
            .with_field("body", "the quick brown"),
    )
    .unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:body_only"))
            .with_field("title", "unrelated words")
            .with_field("body", "the quick brown"),
    )
    .unwrap();
    idx.commit().unwrap();

    // Both `"the quick"` (2 tokens in title, 1 token in body) and `"the qui"*` (2-token
    // prefix in title, 1-token prefix in body) must saturate as ONE BM25F query.
    for q in [r#""the quick""#, r#""the qui"*"#] {
        let hits = idx.search(q, &EntitySearchOptions::new()).unwrap();
        assert_eq!(hits.len(), 3, "query {q}");
        assert!(
            (hits[0].score - hits[1].score).abs() < 1e-5
                && (hits[1].score - hits[2].score).abs() < 1e-5,
            "k1=0,b=0 mixed-analyzer phrase {q} must share single saturation: {hits:?}"
        );
    }

    // With k1=1.2, b=0.75: sub-additive single saturation across mixed fields
    let cfg_sat = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(2.0),
        EntityFieldConfig::new("body", ["ex:body"])
            .with_analyzer(Analyzer::EnglishLucene)
            .with_boost(1.0),
    ]);
    let mut idx2 = EntityIndex::in_ram_with_budget(cfg_sat, test_budget()).unwrap();
    idx2.upsert_entity(
        EntityDocument::new(EntityId::new("ex:title_only"))
            .with_field("title", "the quick")
            .with_field("body", "other text"),
    )
    .unwrap();
    idx2.upsert_entity(
        EntityDocument::new(EntityId::new("ex:both"))
            .with_field("title", "the quick")
            .with_field("body", "the quick"),
    )
    .unwrap();
    idx2.upsert_entity(
        EntityDocument::new(EntityId::new("ex:body_only"))
            .with_field("title", "other text")
            .with_field("body", "the quick"),
    )
    .unwrap();
    idx2.commit().unwrap();

    let hits = idx2
        .search(r#""the quick""#, &EntitySearchOptions::new())
        .unwrap();
    let s_both = hits
        .iter()
        .find(|h| h.id.subject == "ex:both")
        .unwrap()
        .score;
    let s_title = hits
        .iter()
        .find(|h| h.id.subject == "ex:title_only")
        .unwrap()
        .score;
    let s_body = hits
        .iter()
        .find(|h| h.id.subject == "ex:body_only")
        .unwrap()
        .score;
    assert!(s_both > s_title);
    assert!(s_both < s_title + s_body);
}

/// R2 P2 #3: Multi-token phrase prefixes expand up to 50 completions per segment so
/// later segments are never starved by earlier segments.
#[test]
fn bm25f_phrase_prefix_expands_50_completions_per_segment() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["ex:title"])]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy))
        .unwrap();

    // Segment 0: 50 disjoint `broa00..broa49` completions, with target phrase on `broa49`
    let seg0_docs = (0..50).map(|i| {
        let text = if i == 49 {
            format!("quick broa{i:02}")
        } else {
            format!("other broa{i:02}")
        };
        EntityDocument::new(EntityId::new(format!("ex:s0-{i:02}"))).with_field("title", text)
    });
    idx.index_entities_streaming(seg0_docs).unwrap();
    idx.commit().unwrap();

    // Segment 1: 50 disjoint `brob00..brob49` completions, with target phrase on `brob49`
    let seg1_docs = (0..50).map(|i| {
        let text = if i == 49 {
            format!("quick brob{i:02}")
        } else {
            format!("other brob{i:02}")
        };
        EntityDocument::new(EntityId::new(format!("ex:s1-{i:02}"))).with_field("title", text)
    });
    idx.index_entities_streaming(seg1_docs).unwrap();
    idx.commit().unwrap();

    let hits = idx
        .search(r#""quick bro"*"#, &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(
        subjects(&hits),
        vec!["ex:s0-49", "ex:s1-49"],
        "both segments must receive their own 50-completion prefix expansion budget"
    );
}

/// R2 P2 #4: Incremental `commit()` enforces `max_pending_deletes` before draining the
/// staging map, preserving staged mutations on rejection.
#[test]
fn incremental_commit_enforces_max_pending_deletes_preserving_staging() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);
    let budget = EntityMemoryBudget {
        writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
        max_staging_bytes: 1024 * 1024,
        max_pending_deletes: 1,
        max_hits: 1000,
    };
    let mut idx = EntityIndex::in_ram_with_budget(cfg, budget).unwrap();

    // Brand-new entities require 0 deletes, so committing 2 new entities succeeds
    idx.upsert_entity(EntityDocument::new(EntityId::new("ex:a")).with_field("title", "alpha"))
        .unwrap();
    idx.upsert_entity(EntityDocument::new(EntityId::new("ex:b")).with_field("title", "beta"))
        .unwrap();
    idx.commit().unwrap();
    assert_eq!(idx.num_entities().unwrap(), 2);

    // Staging deletion of BOTH committed entities exceeds max_pending_deletes=1 on commit
    idx.delete_entity(&EntityId::new("ex:a")).unwrap();
    idx.delete_entity(&EntityId::new("ex:b")).unwrap();
    let staged_before = idx.staging_bytes();
    assert!(staged_before > 0);

    assert!(matches!(
        idx.commit(),
        Err(EntityError::MemoryBudgetExceeded {
            used_bytes: 2,
            limit_bytes: 1
        })
    ));
    // Staging map must be completely preserved, pending_deletes stays 0, committed docs intact
    assert_eq!(idx.staging_bytes(), staged_before);
    assert_eq!(idx.pending_deletes(), 0);
    assert_eq!(idx.num_entities().unwrap(), 2);

    // Rolling back and deleting 1 entity per commit succeeds within budget=1
    idx.rollback().unwrap();
    idx.delete_entity(&EntityId::new("ex:a")).unwrap();
    idx.commit().unwrap();
    assert_eq!(idx.num_entities().unwrap(), 1);
    idx.delete_entity(&EntityId::new("ex:b")).unwrap();
    idx.commit().unwrap();
    assert_eq!(idx.num_entities().unwrap(), 0);
}

/// R2 P2 #5: Real F03 v2 schema (`key`, `s`, `p`, `o` fast literal key, `g`, `lang`,
/// non-stored `text`, no `entity.meta`), unambiguous `urn:x-sparkles:rawkey:61` IRI, and
/// `include_fields: true` populated from fast `o` vocabulary keys.
#[test]
fn legacy_v2_real_f03_schema_rawkey_iri_and_include_fields_from_o() {
    use tantivy::schema::{
        BytesOptions, FAST, IndexRecordOption, STRING, Schema, TextFieldIndexing, TextOptions,
    };

    let dir = TempDir::new("real-f03-v2");
    {
        // Exact F03 format-2 schema from crates/sparkles-core/src/text.rs:1052-1082
        let mut sb = Schema::builder();
        let bytes_indexed = BytesOptions::default().set_indexed();
        let key = sb.add_bytes_field("key", bytes_indexed.clone());
        let s = sb.add_bytes_field("s", bytes_indexed.set_fast());
        let p = sb.add_text_field("p", STRING | FAST);
        let o = sb.add_bytes_field("o", BytesOptions::default().set_fast());
        let g = sb.add_text_field("g", STRING | FAST);
        let lang = sb.add_text_field("lang", STRING);
        let text = sb.add_text_field(
            "text",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("sparkles_standard")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        );
        let index = tantivy::Index::create_in_dir(dir.path(), sb.build()).unwrap();
        index
            .tokenizers()
            .register("sparkles_standard", standard_analyzer());
        let mut writer: tantivy::IndexWriter = index
            .writer_with_num_threads(1, MIN_WRITER_HEAP_BYTES)
            .unwrap();

        // 1. Real IRI colliding with `urn:x-sparkles:rawkey:61`
        let mut d1 = tantivy::TantivyDocument::default();
        d1.add_bytes(key, b"k1");
        d1.add_bytes(s, b"<urn:x-sparkles:rawkey:61");
        d1.add_text(p, "http://www.w3.org/2000/01/rdf-schema#label");
        d1.add_bytes(o, b"\"Alpha Quokka\xFF@en");
        d1.add_text(g, DEFAULT_GRAPH_IRI);
        d1.add_text(lang, "en");
        d1.add_text(text, "Alpha Quokka");
        writer.add_document(d1).unwrap();

        // 2. Decoy with plain `s = b"a"` (0x61) — must NOT match `with_subject("urn:x-sparkles:rawkey:61")`
        let mut d2 = tantivy::TantivyDocument::default();
        d2.add_bytes(key, b"k2");
        d2.add_bytes(s, b"a");
        d2.add_text(p, "http://www.w3.org/2000/01/rdf-schema#label");
        d2.add_bytes(o, b"\"Decoy Quokka\xFF");
        d2.add_text(g, DEFAULT_GRAPH_IRI);
        d2.add_text(text, "Decoy Quokka");
        writer.add_document(d2).unwrap();

        // 3. Second literal for `<urn:x-sparkles:rawkey:61` (multi-literal quad granularity)
        let mut d3 = tantivy::TantivyDocument::default();
        d3.add_bytes(key, b"k3");
        d3.add_bytes(s, b"<urn:x-sparkles:rawkey:61");
        d3.add_text(p, "http://www.w3.org/2000/01/rdf-schema#comment");
        d3.add_bytes(o, b"\"Second Quokka Literal\xFF");
        d3.add_text(g, DEFAULT_GRAPH_IRI);
        d3.add_text(text, "Second Quokka Literal");
        writer.add_document(d3).unwrap();

        let mut prepared = writer.prepare_commit().unwrap();
        prepared.set_payload(r#"{"format":2,"seq":7,"epoch":1,"config":"abc"}"#);
        prepared.commit().unwrap();
    }

    // Open WITHOUT any `entity.meta` — pure F03 format-2 directory
    let idx = EntityIndex::open(dir.path()).unwrap();
    assert_eq!(idx.format_version(), LEGACY_FORMAT_VERSION_V2);
    assert!(idx.is_read_only());

    // Filtering by `urn:x-sparkles:rawkey:61` matches ONLY the real IRI's 2 quads (not decoy `b"a"`)
    // AND `include_fields: true` recovers full original literals from fast column `o`!
    let hits = idx
        .search(
            "quokka",
            &EntitySearchOptions::new()
                .with_subject("urn:x-sparkles:rawkey:61")
                .with_include_fields(true),
        )
        .unwrap();
    assert_eq!(hits.len(), 2);
    assert!(
        hits.iter()
            .all(|h| h.id.subject == "urn:x-sparkles:rawkey:61")
    );
    let mut lits: Vec<String> = hits
        .iter()
        .flat_map(|h| h.fields.as_ref().unwrap()["text"].clone())
        .collect();
    lits.sort();
    assert_eq!(lits, vec!["Alpha Quokka", "Second Quokka Literal"]);

    // Streaming `include_fields: true` also decodes fast `o` cleanly
    let mut streamed_lits = Vec::new();
    idx.stream_matches(
        "quokka",
        &EntitySearchOptions::new()
            .with_subject("urn:x-sparkles:rawkey:61")
            .with_include_fields(true),
        |h| {
            streamed_lits.extend(h.fields.unwrap()["text"].clone());
            Ok(true)
        },
    )
    .unwrap();
    streamed_lits.sort();
    assert_eq!(streamed_lits, vec!["Alpha Quokka", "Second Quokka Literal"]);
}

/// R3 P2 #1: One-token quoted prefix (`"bro"*` or mixed-analyzer `"the bro"*` after
/// English stop-word removal) preserves full prefix coverage past 50 terms per segment,
/// while multi-token positional phrases retain their 50-term per-segment expansion cap.
#[test]
fn one_token_quoted_prefix_covers_all_matches_past_50() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["ex:title"]).with_boost(2.0), // standard
        EntityFieldConfig::new("body", ["ex:body"])
            .with_analyzer(Analyzer::EnglishLucene) // drops "the"
            .with_boost(1.0),
    ]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy))
        .unwrap();

    // 55 distinct entities in ONE segment: `bro00..bro54`
    let docs = (0..55).map(|i| {
        EntityDocument::new(EntityId::new(format!("ex:e{i:02}")))
            .with_field("title", format!("quick bro{i:02}"))
            .with_field("body", format!("the bro{i:02}"))
    });
    idx.index_entities_streaming(docs).unwrap();
    idx.commit().unwrap();

    // 1. Single-token quoted prefix `"bro"*` on `title` covers ALL 55 entities (including bro50..bro54)
    let single_hits = idx
        .search(r#"title:"bro"*"#, &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(single_hits.len(), 55);
    assert!(subjects(&single_hits).contains(&"ex:e50"));
    assert!(subjects(&single_hits).contains(&"ex:e54"));
    assert!(
        single_hits
            .iter()
            .all(|h| h.score.is_finite() && h.score > 0.0)
    );

    // 2. Mixed-analyzer `"the bro"*`: `body` (English) drops "the" to a 1-token prefix and
    //    covers ALL 55 entities through the unified BM25F phrase scorer
    let mixed_hits = idx
        .search(r#""the bro"*"#, &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(mixed_hits.len(), 55);
    assert!(subjects(&mixed_hits).contains(&"ex:e50"));
    assert!(subjects(&mixed_hits).contains(&"ex:e54"));
    assert!(
        mixed_hits
            .iter()
            .all(|h| h.score.is_finite() && h.score > 0.0)
    );

    // 3. Multi-token positional `"quick bro"*` on `title` retains the 50-term per-segment bound
    let positional_hits = idx
        .search(r#"title:"quick bro"*"#, &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(positional_hits.len(), 50);
}

/// R3 P2 #2: Canonical legacy blank node `_:b80` (`0x5f || u64_be(0x80)`) never collides
/// with the legal IRI `<urn:x-sparkles:rawkey:5f0000000000000080>` in the same legacy v2
/// index, while genuine non-canonical raw bytes still round-trip via `urn:x-sparkles:rawkey:...`.
#[test]
fn legacy_v2_rawkey_iri_does_not_collide_with_canonical_blank_node() {
    use tantivy::schema::{
        BytesOptions, FAST, IndexRecordOption, STRING, Schema, TextFieldIndexing, TextOptions,
    };

    let dir = TempDir::new("legacy-v2-bn80-collision");
    let bn80 = [b'_', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80];
    let bn80_iri = "urn:x-sparkles:rawkey:5f0000000000000080";
    let non_canonical = [b'(', 0xFF, 0xFE];

    {
        let mut sb = Schema::builder();
        let bytes_indexed = BytesOptions::default().set_indexed();
        let key = sb.add_bytes_field("key", bytes_indexed.clone());
        let s = sb.add_bytes_field("s", bytes_indexed.set_fast());
        let p = sb.add_text_field("p", STRING | FAST);
        let o = sb.add_bytes_field("o", BytesOptions::default().set_fast());
        let g = sb.add_text_field("g", STRING | FAST);
        let lang = sb.add_text_field("lang", STRING);
        let text = sb.add_text_field(
            "text",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("sparkles_standard")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        );
        let index = tantivy::Index::create_in_dir(dir.path(), sb.build()).unwrap();
        index
            .tokenizers()
            .register("sparkles_standard", standard_analyzer());
        let mut writer: tantivy::IndexWriter = index
            .writer_with_num_threads(1, MIN_WRITER_HEAP_BYTES)
            .unwrap();

        // 1. Canonical blank node `_:b80`
        let mut d1 = tantivy::TantivyDocument::default();
        d1.add_bytes(key, b"k1");
        d1.add_bytes(s, &bn80);
        d1.add_text(p, "http://www.w3.org/2000/01/rdf-schema#label");
        d1.add_bytes(o, b"\"Blank Node Quokka\xFF");
        d1.add_text(g, DEFAULT_GRAPH_IRI);
        d1.add_text(lang, "");
        d1.add_text(text, "Blank Node Quokka");
        writer.add_document(d1).unwrap();

        // 2. Legal IRI whose hex suffix equals `bn80`
        let mut d2 = tantivy::TantivyDocument::default();
        d2.add_bytes(key, b"k2");
        d2.add_bytes(s, format!("<{bn80_iri}").as_bytes());
        d2.add_text(p, "http://www.w3.org/2000/01/rdf-schema#label");
        d2.add_bytes(o, b"\"IRI Quokka\xFF@en");
        d2.add_text(g, DEFAULT_GRAPH_IRI);
        d2.add_text(lang, "en");
        d2.add_text(text, "IRI Quokka");
        writer.add_document(d2).unwrap();

        // 3. Genuine non-canonical raw binary key
        let mut d3 = tantivy::TantivyDocument::default();
        d3.add_bytes(key, b"k3");
        d3.add_bytes(s, &non_canonical);
        d3.add_text(p, "http://www.w3.org/2000/01/rdf-schema#label");
        d3.add_bytes(o, b"\"Raw Binary Quokka\xFF");
        d3.add_text(g, DEFAULT_GRAPH_IRI);
        d3.add_text(lang, "");
        d3.add_text(text, "Raw Binary Quokka");
        writer.add_document(d3).unwrap();

        let mut prepared = writer.prepare_commit().unwrap();
        prepared.set_payload(r#"{"format":2,"seq":1,"epoch":1,"config":"abc"}"#);
        prepared.commit().unwrap();
    }

    let idx = EntityIndex::open(dir.path()).unwrap();
    assert_eq!(idx.format_version(), LEGACY_FORMAT_VERSION_V2);

    // Unfiltered returns all 3 distinct subjects
    let all = idx
        .search(
            "quokka",
            &EntitySearchOptions::new().with_include_fields(true),
        )
        .unwrap();
    assert_eq!(all.len(), 3);
    assert!(subjects(&all).contains(&"_:b80"));
    assert!(subjects(&all).contains(&bn80_iri));
    assert!(subjects(&all).contains(&"urn:x-sparkles:rawkey:28fffe"));

    // Filtering by `urn:x-sparkles:rawkey:5f0000000000000080` returns ONLY the IRI, NOT `_:b80`
    let iri_hits = idx
        .search(
            "quokka",
            &EntitySearchOptions::new()
                .with_subject(bn80_iri)
                .with_include_fields(true),
        )
        .unwrap();
    assert_eq!(subjects(&iri_hits), vec![bn80_iri]);
    assert_eq!(
        iri_hits[0].fields.as_ref().unwrap()["text"],
        vec!["IRI Quokka"]
    );

    // Filtering by `_:b80` returns ONLY the blank node
    let bn_hits = idx
        .search(
            "quokka",
            &EntitySearchOptions::new()
                .with_subject("_:b80")
                .with_include_fields(true),
        )
        .unwrap();
    assert_eq!(subjects(&bn_hits), vec!["_:b80"]);
    assert_eq!(
        bn_hits[0].fields.as_ref().unwrap()["text"],
        vec!["Blank Node Quokka"]
    );

    // Filtering by non-canonical raw key returns ONLY the raw binary key
    let raw_hits = idx
        .search(
            "quokka",
            &EntitySearchOptions::new()
                .with_subject("urn:x-sparkles:rawkey:28fffe")
                .with_include_fields(true),
        )
        .unwrap();
    assert_eq!(subjects(&raw_hits), vec!["urn:x-sparkles:rawkey:28fffe"]);
    assert_eq!(
        raw_hits[0].fields.as_ref().unwrap()["text"],
        vec!["Raw Binary Quokka"]
    );
}

/// R3 P2 #3: Stale sibling staging directories matching the exact current PID & initial
/// sequence numbers (simulating PID reuse across restart) are skipped automatically.
#[test]
fn create_retries_past_stale_staging_dir_at_exact_first_candidate_path() {
    let dir = TempDir::new("pid-reuse-orphan");
    let target = dir.path().join("index");
    let pid = std::process::id();

    // Occupy the exact first 256 candidate staging paths for this PID so the very first
    // `create_dir` attempt is guaranteed to hit `ErrorKind::AlreadyExists`.
    let mut orphans = Vec::with_capacity(256);
    for seq in 0..256u64 {
        let p = dir.path().join(format!(".index.init.{pid}.{seq}"));
        std::fs::create_dir(&p).unwrap();
        orphans.push(p);
    }

    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);
    {
        let mut idx = EntityIndex::create_with_budget(&target, cfg, test_budget()).unwrap();
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:restarted")).with_field("title", "phoenix"),
        )
        .unwrap();
        idx.commit().unwrap();
    }

    let reopened = EntityIndex::open_read_only(&target).unwrap();
    assert_eq!(
        subjects(
            &reopened
                .search("phoenix", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:restarted"]
    );

    for p in orphans {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// R3 P2 #4: Creating an index at `"."` (in an empty working directory) and at paths with
/// trailing `/.` (`existing/.` and `new_index/.`) resolves cleanly without `EBUSY`.
#[test]
fn create_supports_dot_and_trailing_dot_paths() {
    use std::sync::Mutex;

    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);

    // 1. Existing empty directory with trailing `/.`
    let dir_a = TempDir::new("trailing-dot-existing");
    let trailing_existing = dir_a.path().join(".");
    {
        let mut idx =
            EntityIndex::create_with_budget(&trailing_existing, cfg.clone(), test_budget())
                .unwrap();
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:dot1")).with_field("title", "alpha"),
        )
        .unwrap();
        idx.commit().unwrap();
    }
    let reopened_a = EntityIndex::open_read_only(&trailing_existing).unwrap();
    assert_eq!(
        subjects(
            &reopened_a
                .search("alpha", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:dot1"]
    );

    // 2. Non-existent leaf directory with trailing `/.`
    let dir_b = TempDir::new("trailing-dot-missing");
    let trailing_missing = dir_b.path().join("leaf").join(".");
    {
        let mut idx =
            EntityIndex::create_with_budget(&trailing_missing, cfg.clone(), test_budget()).unwrap();
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:dot2")).with_field("title", "beta"),
        )
        .unwrap();
        idx.commit().unwrap();
    }
    let reopened_b = EntityIndex::open_read_only(dir_b.path().join("leaf")).unwrap();
    assert_eq!(
        subjects(
            &reopened_b
                .search("beta", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:dot2"]
    );

    // 3. Literal `"."` inside a fresh empty working directory (guarded by CWD_LOCK + RAII restore)
    static CWD_LOCK: Mutex<()> = Mutex::new(());
    let _guard = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir_cwd = TempDir::new("create-in-cwd");
    let orig_cwd = std::env::current_dir().unwrap();
    struct RestoreCwd(PathBuf);
    impl Drop for RestoreCwd {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }
    let _restore = RestoreCwd(orig_cwd);

    std::env::set_current_dir(dir_cwd.path()).unwrap();
    {
        let mut idx = EntityIndex::create_with_budget(".", cfg, test_budget()).unwrap();
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:cwd")).with_field("title", "gamma"),
        )
        .unwrap();
        idx.commit().unwrap();
    }
    // Reopening `"."` immediately after `create(".", ...)` must see the published index
    // (confirming cwd's inode was preserved).
    {
        let reopened_cwd = EntityIndex::open(".").unwrap();
        assert_eq!(
            subjects(
                &reopened_cwd
                    .search("gamma", &EntitySearchOptions::new())
                    .unwrap()
            ),
            vec!["ex:cwd"]
        );
    }
}

/// R3 P2 #5: `create` keeps exclusive writer ownership across publication so a competing
/// `EntityIndex::open` racing against publication cannot steal `.tantivy-writer.lock`.
#[test]
fn create_retains_exclusive_writer_against_competing_open() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);

    for round in 0..8 {
        let dir = TempDir::new(&format!("create-race-{round}"));
        let stop = Arc::new(AtomicBool::new(false));
        let stolen = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let path = dir.path().to_path_buf();
            let stop_c = Arc::clone(&stop);
            let stolen_c = Arc::clone(&stolen);
            handles.push(std::thread::spawn(move || {
                while !stop_c.load(Ordering::Acquire) {
                    if EntityIndex::open_with_budget(&path, test_budget()).is_ok() {
                        stolen_c.fetch_add(1, Ordering::AcqRel);
                        break;
                    }
                    std::thread::yield_now();
                }
            }));
        }

        // Creator must always win and retain its writer lock while alive
        let mut idx = EntityIndex::create_with_budget(dir.path(), cfg.clone(), test_budget())
            .expect("creator must win exclusive writer ownership");
        idx.upsert_entity(
            EntityDocument::new(EntityId::new(format!("ex:r{round}"))).with_field("title", "won"),
        )
        .unwrap();
        idx.commit().unwrap();

        // Read-only readers work immediately once published
        let ro = EntityIndex::open_read_only(dir.path()).unwrap();
        assert_eq!(
            subjects(&ro.search("won", &EntitySearchOptions::new()).unwrap()),
            vec![format!("ex:r{round}").as_str()]
        );

        stop.store(true, Ordering::Release);
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(
            stolen.load(Ordering::Acquire),
            0,
            "competing open() stole writer lock during create() in round {round}"
        );
    }
}

/// R4 P2 #1: An abandoned partial init (simulating an abrupt exit between publication and
/// the final `entity.meta` rename) is safely recovered on retry, while unrelated sentinel
/// files and live locked inits are never touched.
#[test]
fn abandoned_partial_init_recovers_on_retry_while_preserving_sentinels_and_live_locks() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);

    // 1. Simulated abrupt exit leaving only init-owned files and a nonempty unlocked `.entity.init.lock`
    let abandoned = TempDir::new("abandoned-init");
    std::fs::write(abandoned.path().join("meta.json"), b"{}").unwrap();
    std::fs::write(abandoned.path().join(".entity.meta.staged"), b"partial").unwrap();
    std::fs::write(
        abandoned.path().join(".entity.init.lock"),
        b"abandoned-nonce:1",
    )
    .unwrap();

    assert!(EntityIndex::open(abandoned.path()).is_err());
    {
        let mut idx =
            EntityIndex::create_with_budget(abandoned.path(), cfg.clone(), test_budget()).unwrap();
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:recovered")).with_field("title", "clean"),
        )
        .unwrap();
        idx.commit().unwrap();
    }
    assert_eq!(
        subjects(
            &EntityIndex::open_read_only(abandoned.path())
                .unwrap()
                .search("clean", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:recovered"]
    );

    // 2. Same init files PLUS an unrelated sentinel file -> create MUST refuse and preserve sentinel
    let with_sentinel = TempDir::new("abandoned-with-sentinel");
    std::fs::write(with_sentinel.path().join("meta.json"), b"{}").unwrap();
    std::fs::write(with_sentinel.path().join(".entity.meta.staged"), b"partial").unwrap();
    std::fs::write(
        with_sentinel.path().join(".entity.init.lock"),
        b"abandoned-nonce:2",
    )
    .unwrap();
    std::fs::write(with_sentinel.path().join("sentinel.txt"), b"keep me").unwrap();

    assert!(
        EntityIndex::create_with_budget(with_sentinel.path(), cfg.clone(), test_budget()).is_err()
    );
    assert_eq!(
        std::fs::read(with_sentinel.path().join("sentinel.txt")).unwrap(),
        b"keep me"
    );

    // 3. Actively locked `.entity.init.lock` (simulating a live concurrent creator) ->
    //    create MUST refuse without deleting any file
    let live_locked = TempDir::new("live-init-lock");
    std::fs::write(live_locked.path().join("meta.json"), b"{}").unwrap();
    std::fs::write(live_locked.path().join(".entity.meta.staged"), b"in-flight").unwrap();
    let mut lock_file = {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(0x4); // FILE_SHARE_DELETE
        }
        opts.open(live_locked.path().join(".entity.init.lock"))
            .unwrap()
    };
    lock_file.try_lock().unwrap();
    std::io::Write::write_all(&mut lock_file, b"live-nonce:3").unwrap();

    assert!(EntityIndex::create_with_budget(live_locked.path(), cfg, test_budget()).is_err());
    assert!(live_locked.path().join("meta.json").exists());
    assert!(live_locked.path().join(".entity.meta.staged").exists());
    drop(lock_file);
}

/// R4 P2 #2: Broad 1-token quoted prefixes with 1,000+ distinct completions in one segment
/// execute via min-heap k-way postings union (no quadratic cursor scan), preserving full
/// coverage, multi-term frequency summation, bounded top-k, and conjunction seek.
#[test]
fn broad_one_token_prefix_scales_past_1000_completions_in_one_segment() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["ex:title"])]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy))
        .unwrap();

    // 1,200 distinct entities in ONE segment with unique prefix completions `bro0000..bro1199`.
    // Entity `ex:e0600` has TWO distinct prefix completions (`bro0600 bro9999`) so its summed
    // term frequency across heap cursors strictly outscores single-completion matches.
    let docs = (0..1_200).map(|i| {
        let graph = if i % 100 == 0 {
            "ex:g_special"
        } else {
            DEFAULT_GRAPH_IRI
        };
        let text = if i == 600 {
            format!("bro{i:04} bro9999")
        } else {
            format!("bro{i:04} filler")
        };
        EntityDocument::new(EntityId::in_graph(format!("ex:e{i:04}"), graph))
            .with_field("title", text)
    });
    idx.index_entities_streaming(docs).unwrap();
    idx.commit().unwrap();

    // Full coverage across all 1,200 completions
    let all = idx
        .search(r#"title:"bro"*"#, &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(all.len(), 1_200);
    assert_eq!(all[0].id.subject, "ex:e0600");
    assert!(all[0].score > all[1].score);
    assert!(all.iter().all(|h| h.score.is_finite() && h.score > 0.0));

    // Bounded top-k with limit=5
    let top5 = idx
        .search(r#"title:"bro"*"#, &EntitySearchOptions::new().with_limit(5))
        .unwrap();
    assert_eq!(top5.len(), 5);
    assert_eq!(top5[0].id.subject, "ex:e0600");

    // Conjunction + graph filter exercises `PostingsUnion::seek` skipping non-matching docs
    let filtered = idx
        .search(
            r#"title:"bro"*"#,
            &EntitySearchOptions::new().with_graph(GraphFilter::Only(vec!["ex:g_special".into()])),
        )
        .unwrap();
    assert_eq!(filtered.len(), 12);
    assert_eq!(filtered[0].id.subject, "ex:e0600");
}

/// R4 P2 #3: Valid non-UTF-8 Unix directory names (containing byte `0xff`) succeed cleanly
/// for both non-existent and pre-created empty destinations.
#[cfg(unix)]
#[test]
fn create_and_open_support_non_utf8_unix_directory_names() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let parent = TempDir::new("non-utf8-parent");
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);

    // 1. Non-existent target with raw `0xff` byte in leaf name
    let missing_leaf = parent.path().join(OsStr::from_bytes(b"index-\xff-new"));
    {
        let mut idx =
            EntityIndex::create_with_budget(&missing_leaf, cfg.clone(), test_budget()).unwrap();
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:raw1")).with_field("title", "bytes"),
        )
        .unwrap();
        idx.commit().unwrap();
    }
    let reopened1 = EntityIndex::open_read_only(&missing_leaf).unwrap();
    assert_eq!(
        subjects(
            &reopened1
                .search("bytes", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:raw1"]
    );

    // 2. Existing empty directory with raw `0xff` byte in leaf name
    let existing_leaf = parent.path().join(OsStr::from_bytes(b"index-\xff-empty"));
    std::fs::create_dir(&existing_leaf).unwrap();
    {
        let mut idx = EntityIndex::create_with_budget(&existing_leaf, cfg, test_budget()).unwrap();
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:raw2")).with_field("title", "unix"),
        )
        .unwrap();
        idx.commit().unwrap();
    }
    let reopened2 = EntityIndex::open_read_only(&existing_leaf).unwrap();
    assert_eq!(
        subjects(
            &reopened2
                .search("unix", &EntitySearchOptions::new())
                .unwrap()
        ),
        vec!["ex:raw2"]
    );
}

#[test]
fn changed_field_lengths_and_join_filters_use_live_documents() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("name", ["urn:name"])]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    let make = |id: &str, text: &str| {
        let mut doc = EntityDocument::new(EntityId::in_graph(id, DEFAULT_GRAPH_IRI));
        doc.add_value("name", text);
        doc
    };
    idx.index_entities_streaming([make("a", "red fox"), make("b", "red fox")])
        .unwrap();
    idx.commit().unwrap();
    let opts = EntitySearchOptions {
        subjects: Some(vec!["a".into()]),
        max_hits: Some(1),
        ..Default::default()
    };
    let scores =
        |idx: &EntityIndex| ["red", r#""red fox""#].map(|q| idx.search(q, &opts).unwrap()[0].score);
    let before = scores(&idx);
    for text in ["red fox jumps over the moon", "red fox"] {
        idx.upsert_entity(make("b", text)).unwrap();
        idx.commit().unwrap();
    }
    assert_eq!(scores(&idx), before);
    assert_eq!(idx.field_stats("name").unwrap().total_tokens, 4);
}

#[test]
fn quoted_prefix_obeys_memory_and_cancellation_through_statistics_and_scoring() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("name", ["urn:name"])]);
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    let mut doc = EntityDocument::new(EntityId::new("urn:one"));
    let words = (0..2048)
        .map(|i| format!("pre{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    doc.add_value("name", &words);
    idx.index_entities_streaming([doc]).unwrap();
    idx.commit().unwrap();
    let opts = EntitySearchOptions {
        limit: Some(1),
        ..Default::default()
    };
    let query = r#""pre"*"#;
    let mut remaining = 8192usize;
    let refused = idx.search_controlled(query, &opts, |bytes| {
        remaining = remaining.checked_sub(bytes).ok_or("memory")?;
        Ok::<(), &str>(())
    });
    assert_eq!(refused.unwrap_err(), "memory");
    // The first expansion collects union DF, the second builds the scorer.
    // Cancel in each pass after the terms have been collected.
    for pass in 1..=2 {
        let mut expanded = 0;
        let interrupted = idx.search_controlled(query, &opts, |bytes| {
            if bytes > 0 {
                expanded += 1;
            }
            if bytes == 0 && expanded >= pass * 2048 {
                return Err("cancelled");
            }
            Ok(())
        });
        assert_eq!(interrupted.unwrap_err(), "cancelled");
    }
    assert_eq!(subjects(&idx.search(query, &opts).unwrap()), ["urn:one"]);
}
