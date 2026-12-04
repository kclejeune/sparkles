#![cfg(feature = "text")]

use sparkles_text::entity::{
    DEFAULT_GRAPH_IRI, ENTITY_FORMAT_VERSION, LEGACY_FORMAT_VERSION_V1, LEGACY_FORMAT_VERSION_V2,
    META_FILE_NAME, MIN_WRITER_HEAP_BYTES, encode_meta,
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

    // Entity 1: "quokka" in name, "marsupial" in body (must match `name:quokka AND body:marsupial`)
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
    // Entity 2: both words in name only (must NOT match `name:quokka AND body:marsupial`)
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
    // Entity 3: unrelated
    let e3 = EntityDocument::new(EntityId::new("http://example.org/platypus"))
        .with_field("name", "Platypus")
        .with_field("body", "Semi-aquatic egg-laying mammal");

    idx.upsert_entity(e1).unwrap();
    idx.upsert_entity(e2).unwrap();
    idx.upsert_entity(e3).unwrap();
    idx.commit().unwrap();

    assert_eq!(idx.num_entities().unwrap(), 3);

    // F03 item 35 acceptance criterion:
    let hits = idx
        .search(
            "name:quokka AND body:marsupial",
            &EntitySearchOptions::new(),
        )
        .unwrap();
    assert_eq!(subjects(&hits), vec!["http://example.org/quokka"]);
    assert_eq!(hits[0].rank, 1);

    // Unqualified query matches both entities containing "quokka"
    let hits = idx.search("quokka", &EntitySearchOptions::new()).unwrap();
    assert_eq!(hits.len(), 2);
    // Shorter `name` field ("Quokka", len 1) outranks longer `name` ("Quokka marsupial", len 2)
    assert_eq!(
        subjects(&hits),
        vec!["http://example.org/quokka", "http://example.org/label_only"]
    );

    // Per-field lengths and collection stats are tracked independently per field
    let name_stats = idx.field_stats("name").unwrap();
    let body_stats = idx.field_stats("body").unwrap();
    assert_eq!(name_stats.entity_docs, 3);
    assert_eq!(name_stats.total_tokens, 4); // "quokka"(1) + "quokka marsupial"(2) + "platypus"(1)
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
        EntityFieldConfig::new("code", ["ex:code"]).with_boost(1.5), // standard (no stemming, ASCII-folding)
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

    // EnglishLucene stems "running" -> "run" in `en_title`, while standard analyzer in `code` does NOT stem.
    let hits = idx
        .search("en_title:run", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&hits), vec!["ex:doc1"]);

    let hits = idx.search("code:run", &EntitySearchOptions::new()).unwrap();
    assert!(hits.is_empty(), "standard analyzer in `code` must not stem");

    let hits = idx
        .search("code:running", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&hits), vec!["ex:doc2"]);

    // Unqualified `running` is analyzed per field: stems to "run" for `en_title` (hits doc1)
    // and stays "running" for `code` (hits doc2).
    let hits = idx.search("running", &EntitySearchOptions::new()).unwrap();
    assert_eq!(hits.len(), 2);
    assert!(subjects(&hits).contains(&"ex:doc1"));
    assert!(subjects(&hits).contains(&"ex:doc2"));

    // FrenchLight elides "l'" and stems French words
    let hits = idx
        .search("fr_desc:homme", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&hits), vec!["ex:doc1"]);

    // Standard analyzer folds ASCII ("café" -> "cafe")
    let hits = idx
        .search("code:cafe", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&hits), vec!["ex:doc1"]);

    // CJK bigram analyzer segments Han characters
    let hits = idx
        .search("cjk_name:東京", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&hits), vec!["ex:doc1"]);

    // Stop word behavior differs per analyzer: "the" is removed by EnglishLucene (`en_title`),
    // but kept by standard analyzer (`code`).
    assert!(matches!(
        idx.search("en_title:the", &EntitySearchOptions::new()),
        Err(EntityError::QueryParse(_))
    ));
    let hits = idx.search("the", &EntitySearchOptions::new()).unwrap();
    assert_eq!(subjects(&hits), vec!["ex:doc2"]);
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
    // Give every doc the exact same field lengths (2 tokens in title, 2 tokens in body)
    // so `dl / avgdl == 1.0` for all fields, isolating boost weight & cross-field saturation!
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

    // Higher-boost field strictly outranks lower-boost field
    assert!(
        s_title > s_body,
        "title ({s_title}) must outrank body ({s_body})"
    );
    // Cross-field match outranks single-field match...
    assert!(
        s_both > s_title,
        "both ({s_both}) must outrank title ({s_title})"
    );
    // ...AND is strictly sub-additive due to BM25F single-saturation over pseudo_tf!
    assert!(
        s_both < s_title + s_body,
        "BM25F must saturate across fields: both ({s_both}) < title ({s_title}) + body ({s_body})"
    );

    // Check exact BM25F ratio between docs (independent of IDF):
    // pseudo_tf(title) = 3.0, pseudo_tf(body) = 1.0, pseudo_tf(both) = 4.0
    let expected_title_over_body =
        ((w_title * (k1 + 1.0)) / (w_title + k1)) / ((w_body * (k1 + 1.0)) / (w_body + k1));
    let expected_both_over_body = (((w_title + w_body) * (k1 + 1.0)) / (w_title + w_body + k1))
        / ((w_body * (k1 + 1.0)) / (w_body + k1));
    assert!(
        ((s_title / s_body) - expected_title_over_body).abs() < 1e-4,
        "got {}, expected {expected_title_over_body}",
        s_title / s_body
    );
    assert!(
        ((s_both / s_body) - expected_both_over_body).abs() < 1e-4,
        "got {}, expected {expected_both_over_body}",
        s_both / s_body
    );

    // Verify BM25F explain output contains field breakdown
    let exp = idx
        .explain(
            "quokka",
            &EntitySearchOptions::new(),
            &EntityId::new("ex:both"),
        )
        .unwrap()
        .expect("explanation");
    assert!(exp.contains("BM25F"));

    // Per-field `b_f` length normalization check:
    // Field `normed` has b=0.75 (shorter outranks longer); field `flat` has b=0.0 (equal score).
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
    // Equal scores share competition rank 1 and tie-break deterministically by EntityId
    assert_eq!(flat_hits[0].rank, 1);
    assert_eq!(flat_hits[1].rank, 1);
    assert_eq!(subjects(&flat_hits), vec!["ex:long", "ex:short"]);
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

    // Phrase scoped to field
    let hits = idx
        .search(r#"title:"brown fox""#, &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&hits), vec!["ex:e1"]);

    // Sloppy phrase scoped to field
    let hits = idx
        .search(r#"body:"fox brown"~2"#, &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&hits), vec!["ex:e2"]);

    // Wildcard, fuzzy, regex, range scoped to field (equal regex scores tie-break by EntityId)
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

    // `field:*` matches only entities where that field is populated (e2 has no `tag`)
    let tagged = idx.search("tag:*", &EntitySearchOptions::new()).unwrap();
    assert_eq!(subjects(&tagged), vec!["ex:e1", "ex:e3"]);

    // Field-scoped group with nested override and exclusion
    let hits = idx
        .search(
            "title:(brown AND (fox OR bears)) AND -body:mountain",
            &EntitySearchOptions::new(),
        )
        .unwrap();
    assert_eq!(subjects(&hits), vec!["ex:e1"]);

    // Unknown inline field fails cleanly
    assert!(matches!(
        idx.search("nonexistent:fox", &EntitySearchOptions::new()),
        Err(EntityError::QueryParse(_))
    ));

    // Explicit field filter restricts unqualified queries
    let opts_title = EntitySearchOptions::new().with_fields(["title"]);
    let hits = idx.search("fox", &opts_title).unwrap();
    assert_eq!(subjects(&hits), vec!["ex:e1"]);

    // Inline field outside explicit filter is rejected
    assert!(matches!(
        idx.search("body:fox", &opts_title),
        Err(EntityError::QueryParse(_))
    ));

    // Unknown field in explicit filter fails with UnknownField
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

    // Same subject in default graph and named graph are distinct entities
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

    assert_eq!(idx.num_entities().unwrap(), 3);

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
    assert!(named_only.iter().all(|h| h.id.graph != DEFAULT_GRAPH_IRI));

    let g1_only = idx
        .search(
            "quokka",
            &EntitySearchOptions::new().with_graph(GraphFilter::Only(vec!["ex:g1".into()])),
        )
        .unwrap();
    assert_eq!(g1_only.len(), 1);
    assert_eq!(g1_only[0].id, EntityId::in_graph("ex:item", "ex:g1"));
    // Filtered score equals unfiltered score for the same doc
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

    // 1. Initial multi-field insert + pre-commit chained mutation
    idx.upsert_entity(
        EntityDocument::new(id.clone())
            .with_field("title", "Original Title")
            .with_field("body", "Deep dive into memory safety and ownership")
            .with_field("tags", "rust"),
    )
    .unwrap();
    idx.add_field_value(&id, "tags", "systems").unwrap();
    idx.commit().unwrap();

    // 2. Replace ONLY `title` -> `body` and `tags` must remain completely intact!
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

    // 3. Remove a single value from multi-valued `tags` without corrupting other values/fields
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
    assert_eq!(
        subjects(
            &idx.search(
                "title:revised AND body:ownership",
                &EntitySearchOptions::new()
            )
            .unwrap()
        ),
        vec!["ex:book1"]
    );

    // 4. Predicate-based incremental add routes one predicate to BOTH `title` and `title_en`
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
    assert_eq!(
        subjects(
            &idx.search("title:running", &EntitySearchOptions::new())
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

    // 5. Rollback discards staged single-field mutations without affecting committed state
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

    // 6. Delete individual fields; deleting the last remaining field removes the entity
    assert!(idx.delete_field(&id, "title").unwrap());
    assert!(idx.delete_field(&id, "tags").unwrap());
    idx.commit().unwrap();
    assert!(
        idx.search("title:*", &EntitySearchOptions::new())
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
    assert_eq!(idx.num_entities().unwrap(), 1);

    assert!(idx.delete_field(&id, "body").unwrap());
    idx.commit().unwrap();
    assert_eq!(idx.num_entities().unwrap(), 0);
    assert!(idx.get_entity(&id).unwrap().is_none());

    // 7. Deleting an entity and immediately setting one field before commit must NOT
    // resurrect old fields from the committed index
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

    // Reopen from disk, verify config & BM25F ordering, then do a single-field update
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

        // Update ONLY `title` of `ex:doc1` after reopen — `body` must be loaded from disk
        // and preserved intact!
        idx.set_field(&e1, "title", vec!["Fast Streaming Engine".into()])
            .unwrap();
        idx.commit().unwrap();
    }

    // Reopen a second time (read-only) and verify persisted single-field update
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

#[test]
fn refuses_unknown_format_versions_and_corrupt_metadata() {
    let dir = TempDir::new("unknown-ver");
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])]);
    {
        let mut idx = EntityIndex::create_with_budget(dir.path(), cfg, test_budget()).unwrap();
        idx.upsert_entity(EntityDocument::new(EntityId::new("ex:a")).with_field("title", "hello"))
            .unwrap();
        idx.commit().unwrap();
    }

    let meta_path = dir.path().join(META_FILE_NAME);
    let original = std::fs::read(&meta_path).unwrap();

    // 1. Unknown version 99 in entity.meta -> UnsupportedFormatVersion
    let mut future_meta = original.clone();
    future_meta[8..12].copy_from_slice(&99u32.to_le_bytes());
    std::fs::write(&meta_path, &future_meta).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::UnsupportedFormatVersion { found: 99, .. })
    ));

    // 2. Unknown version 0 in entity.meta -> UnsupportedFormatVersion
    let mut zero_meta = original.clone();
    zero_meta[8..12].copy_from_slice(&0u32.to_le_bytes());
    std::fs::write(&meta_path, &zero_meta).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::UnsupportedFormatVersion { found: 0, .. })
    ));

    // 3. Corrupted byte in valid v3 entity.meta -> CorruptMetadata (CRC mismatch)
    let mut corrupt = original.clone();
    corrupt[14] ^= 0xAA;
    std::fs::write(&meta_path, &corrupt).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::CorruptMetadata(_))
    ));

    // 4. Missing entity.meta on a v3 Tantivy index -> CorruptMetadata
    std::fs::remove_file(&meta_path).unwrap();
    assert!(matches!(
        EntityIndex::open(dir.path()),
        Err(EntityError::CorruptMetadata(_))
    ));

    // 5. Standalone Tantivy index whose commit payload declares unknown format version 42
    let dir_payload = TempDir::new("unknown-payload-ver");
    {
        use tantivy::schema::{
            BytesOptions, IndexRecordOption, STRING, Schema, TextFieldIndexing, TextOptions,
        };
        let mut sb = Schema::builder();
        let _s = sb.add_bytes_field("s", BytesOptions::default().set_indexed().set_fast());
        let _g = sb.add_text_field("g", STRING | tantivy::schema::FAST);
        let _text = sb.add_text_field(
            "text",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("sparkles_standard")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        );
        let index = tantivy::Index::create_in_dir(dir_payload.path(), sb.build()).unwrap();
        index
            .tokenizers()
            .register("sparkles_standard", standard_analyzer());
        let mut writer: tantivy::IndexWriter = index
            .writer_with_num_threads(1, MIN_WRITER_HEAP_BYTES)
            .unwrap();
        let mut prepared = writer.prepare_commit().unwrap();
        prepared.set_payload(r#"{"format":42,"seq":1}"#);
        prepared.commit().unwrap();
    }
    assert!(matches!(
        EntityIndex::open(dir_payload.path()),
        Err(EntityError::UnsupportedFormatVersion { found: 42, .. })
    ));
}

#[test]
fn backward_compatible_with_legacy_single_field_v1_and_v2_indexes() {
    use tantivy::schema::{
        BytesOptions, FAST, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing,
        TextOptions,
    };

    // --- Legacy Format Version 1: stored `s`, `g`, single `text` field, no entity.meta ---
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
        d1.add_bytes(s, b"http://example.org/b1");
        d1.add_text(g, DEFAULT_GRAPH_IRI);
        d1.add_text(text, "The Quick Brown Fox");
        writer.add_document(d1).unwrap();

        let mut d2 = tantivy::TantivyDocument::default();
        d2.add_bytes(s, b"http://example.org/b2");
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

    // Shorter literal "Brown Bears" outranks "The Quick Brown Fox"
    let hits = idx_v1.search("brown", &EntitySearchOptions::new()).unwrap();
    assert_eq!(
        subjects(&hits),
        vec!["http://example.org/b2", "http://example.org/b1"]
    );
    // Field-scoped `text:` query also works on legacy single-field indexes
    let hits = idx_v1
        .search("text:fox", &EntitySearchOptions::new())
        .unwrap();
    assert_eq!(subjects(&hits), vec!["http://example.org/b1"]);
    // Streaming matches work on v1
    let mut streamed = Vec::new();
    idx_v1
        .stream_matches("brown", &EntitySearchOptions::new(), |h| {
            streamed.push(h.id.subject);
            Ok(true)
        })
        .unwrap();
    assert_eq!(streamed.len(), 2);
    // Mutations are refused cleanly
    assert!(matches!(
        idx_v1.delete_entity(&EntityId::new("http://example.org/b1")),
        Err(EntityError::ReadOnlyFormat { version: 1 })
    ));

    // --- Legacy Format Version 2: fast-field `s`, `g`, single `text` field + optional v2 meta ---
    let dir_v2 = TempDir::new("legacy-v2");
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

        let mut d1 = tantivy::TantivyDocument::default();
        d1.add_bytes(s, b"http://example.org/runner");
        d1.add_text(g, "http://example.org/g2");
        d1.add_text(text, "Running fast in the rain");
        writer.add_document(d1).unwrap();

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

    let hits = idx_v2
        .search(
            "run",
            &EntitySearchOptions::new().with_graph(GraphFilter::NamedOnly),
        )
        .unwrap();
    assert_eq!(subjects(&hits), vec!["http://example.org/runner"]);
    assert_eq!(hits[0].id.graph, "http://example.org/g2");
    assert!(matches!(
        idx_v2.set_field(&EntityId::new("http://example.org/runner"), "text", vec![]),
        Err(EntityError::ReadOnlyFormat { version: 2 })
    ));
}

#[test]
fn memory_budgets_streaming_ingestion_and_streaming_search() {
    let cfg = EntityConfig::new(vec![
        EntityFieldConfig::new("title", ["rdfs:label"]).with_boost(2.0),
        EntityFieldConfig::new("body", ["schema:description"]).with_boost(1.0),
    ]);

    // 1. Tight staging budget rejects unbounded staging and resets cleanly on commit
    let tight_budget = EntityMemoryBudget {
        writer_heap_bytes: MIN_WRITER_HEAP_BYTES,
        max_staging_bytes: 512,
        max_hits: 10,
    };
    let mut idx = EntityIndex::in_ram_with_budget(cfg, tight_budget).unwrap();
    let big_payload = "word ".repeat(200);
    assert!(matches!(
        idx.upsert_entity(
            EntityDocument::new(EntityId::new("ex:huge")).with_field("body", big_payload)
        ),
        Err(EntityError::MemoryBudgetExceeded { .. })
    ));
    assert_eq!(idx.staging_bytes(), 0);

    // 2. Streaming bulk ingestion writes 50 entities directly to writer with 0 staging RAM
    let stream = (0..50).map(|i| {
        EntityDocument::new(EntityId::new(format!("ex:e{i:03}")))
            .with_field("title", format!("Entity {i}"))
            .with_field("body", format!("common term document number {i}"))
    });
    let written = idx.index_entities_streaming(stream).unwrap();
    assert_eq!(written, 50);
    assert_eq!(idx.staging_bytes(), 0);
    idx.commit().unwrap();
    assert_eq!(idx.num_entities().unwrap(), 50);

    // 3. Unlimited search enforces max_hits (10) during collection
    assert!(matches!(
        idx.search("common", &EntitySearchOptions::new()),
        Err(EntityError::HitLimitExceeded { limit: 10 })
    ));

    // Bounded top-k succeeds using TopDocs min-heap
    let top5 = idx
        .search("common", &EntitySearchOptions::new().with_limit(5))
        .unwrap();
    assert_eq!(top5.len(), 5);

    // 4. Zero-materialization `stream_matches` supports early stopping and max_hits
    let mut seen = 0usize;
    let emitted = idx
        .stream_matches(
            "common",
            &EntitySearchOptions::new().with_max_hits(100),
            |hit| {
                assert!(hit.score > 0.0);
                seen += 1;
                Ok(seen < 7)
            },
        )
        .unwrap();
    assert_eq!(emitted, 7);
    assert_eq!(seen, 7);

    // Without early stop and with max_hits=10, stream_matches refuses overflow cleanly
    assert!(matches!(
        idx.stream_matches("common", &EntitySearchOptions::new(), |_| Ok(true)),
        Err(EntityError::HitLimitExceeded { limit: 10 })
    ));
}

#[test]
fn truncates_long_utf8_literals_on_char_boundary() {
    let cfg = EntityConfig::new(vec![EntityFieldConfig::new("title", ["rdfs:label"])])
        .with_max_text_bytes(10); // cuts inside multi-byte UTF-8 sequence if not aligned
    let mut idx = EntityIndex::in_ram_with_budget(cfg, test_budget()).unwrap();
    idx.upsert_entity(
        EntityDocument::new(EntityId::new("ex:utf8")).with_field("title", "café éééé tailword"),
    )
    .unwrap();
    idx.commit().unwrap();

    // "café" (5 bytes) fits within 10 bytes; "tailword" is past the truncation cap
    let hits = idx.search("cafe", &EntitySearchOptions::new()).unwrap();
    assert_eq!(subjects(&hits), vec!["ex:utf8"]);
    let hits = idx.search("tailword", &EntitySearchOptions::new()).unwrap();
    assert!(hits.is_empty());
}
