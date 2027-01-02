//! Parity of the HTTP API and the library (spec P06 §7.1): every operation of
//! `docs/openapi.json` has one entry in `operations_by_id`. `op!` maps it to the library call that
//! performs it, and `server_only!` names the reason of §6 why it has none. The closures are
//! type-checked and never called, so an entry compiles only when the library call exists
//! with arguments of that shape. A call behind a Cargo feature is checked in builds with
//! that feature (`--features full` checks them all).

#![allow(clippy::unit_arg, unused_must_use)]

use sparkles::Dataset;
use std::collections::BTreeMap;

/// The subsections of §6: why an operation has no library call.
#[derive(Clone, Copy, Debug)]
enum Reason {
    /// §6.1 identities and credentials
    Credentials,
    /// §6.3 HTTP routing state
    Http,
    /// §6.4 the task queue
    Tasks,
    /// §6.5 schedulers
    Schedulers,
    /// §6.6 process and HTTP state
    Process,
    /// §6.7 the MCP transport
    Mcp,
}

#[derive(Clone, Debug)]
enum Entry {
    /// the surface key of the library call
    Op(#[allow(dead_code)] &'static str),
    ServerOnly(#[allow(dead_code)] Reason),
}

/// A value of any type, for arguments whose value does not matter: the closures that
/// use it are never called.
fn any<T>() -> T {
    unreachable!("parity closures are type-checked, never called")
}

macro_rules! op {
    ($id:literal, $key:literal, $f:expr) => {{
        let _check: fn(&Dataset) = $f;
        ($id, Entry::Op($key))
    }};
}

/// An entry whose call needs a Cargo feature: it is checked in builds with the feature.
macro_rules! op_if {
    ($feature:literal, $id:literal, $key:literal, $f:expr) => {{
        #[cfg(feature = $feature)]
        {
            let _check: fn(&Dataset) = $f;
        }
        ($id, Entry::Op($key))
    }};
}

macro_rules! server_only {
    ($id:literal, $reason:expr) => {
        ($id, Entry::ServerOnly($reason))
    };
}

fn entries() -> Vec<(&'static str, Entry)> {
    use Reason::*;
    use sparkles::task::Control;
    vec![
        // ------------------------------------------------ datasets and the catalog
        op!("listDatasets", "catalog.list", |_| {
            any::<sparkles::Catalog>().list();
        }),
        op!("getDataset", "catalog.info", |_| {
            any::<sparkles::Catalog>().info("d");
        }),
        op!("createDataset", "catalog.create", |_| {
            any::<sparkles::Catalog>().create("d", &Default::default());
        }),
        op!("deleteDataset", "catalog.delete", |_| {
            any::<sparkles::Catalog>().delete("d");
        }),
        op!("renameDataset", "catalog.rename", |_| {
            any::<sparkles::Catalog>().rename("d", "renamed");
        }),
        op!("exportArchive", "store.export_archive", |ds| {
            ds.store()
                .export_archive(std::io::sink(), &Default::default());
        }),
        op!("cloneDataset", "catalog.clone_dataset", |_| {
            any::<sparkles::Catalog>().clone_dataset(
                "d",
                "c",
                &Default::default(),
                &Control::none(),
            );
        }),
        op!("listBackupFiles", "catalog.backup_files", |_| {
            any::<sparkles::Catalog>().backup_files();
        }),
        op!("listBackupFilesPost", "catalog.backup_files", |_| {
            any::<sparkles::Catalog>().backup_files();
        }),
        server_only!("setDatasetState", Http),
        op!("getDatasetStats", "dataset.stats", |ds| {
            ds.stats(&Default::default());
        }),
        op!("getDatasetStatsPost", "dataset.stats", |ds| {
            ds.stats(&Default::default());
        }),
        op!("clearCache", "dataset.clear_cache", |ds| ds.clear_cache()),
        op!("compactDataset", "dataset.compact_with", |ds| {
            ds.compact_with(&Default::default(), &Control::none());
        }),
        op!("getCompaction", "settings.compaction.get", |ds| {
            ds.settings().compaction().get();
        }),
        op!("setCompaction", "settings.compaction.set", |ds| {
            ds.settings().compaction().set(Default::default());
        }),
        op!("deleteCompaction", "settings.compaction.reset", |ds| {
            ds.settings().compaction().reset();
        }),
        op!("getQuota", "settings.quota.get", |ds| {
            ds.settings().quota().get();
        }),
        op!("setQuota", "settings.quota.set", |ds| {
            ds.settings().quota().set(1 << 20);
        }),
        op!("deleteQuota", "settings.quota.reset", |ds| {
            ds.settings().quota().reset();
        }),
        op!("getAllPrefixes", "dataset.prefixes", |ds| {
            ds.prefixes();
        }),
        op!("getPrefixes", "dataset.prefixes", |ds| {
            ds.prefixes();
        }),
        op!("addPrefix", "dataset.set_prefix", |ds| {
            ds.set_prefix("ex", "http://ex.org/");
        }),
        op!("putPrefix", "dataset.set_prefix", |ds| {
            ds.set_prefix("ex", "http://ex.org/");
        }),
        op!("deletePrefix", "dataset.remove_prefix", |ds| {
            ds.remove_prefix("ex");
        }),
        // ------------------------------------------- SPARQL and the Graph Store Protocol
        op!("queryGet", "dataset.query_with", |ds| {
            ds.query_with("ASK {}", &Default::default());
        }),
        op!("queryPost", "dataset.query_with", |ds| {
            ds.query_with("ASK {}", &Default::default());
        }),
        op!("sparqlQueryGet", "dataset.query_with", |ds| {
            ds.query_with("ASK {}", &Default::default());
        }),
        op!("sparqlQueryPost", "dataset.query_with", |ds| {
            ds.query_with("ASK {}", &Default::default());
        }),
        op!("datasetGet", "dataset.query_with", |ds| {
            ds.query_with("ASK {}", &Default::default());
        }),
        op!("datasetPost", "dataset.query_with", |ds| {
            ds.query_with("ASK {}", &Default::default());
        }),
        op!("update", "dataset.update_with", |ds| {
            ds.update_with("CLEAR DEFAULT", &Default::default());
        }),
        op!("explainGet", "dataset.explain", |ds| {
            ds.explain("ASK {}", &Default::default());
        }),
        op!("explainPost", "dataset.explain", |ds| {
            ds.explain("ASK {}", &Default::default());
        }),
        op!("getServiceCache", "settings.service_cache.status", |ds| {
            ds.settings().service_cache().status();
        }),
        op!("setServiceCache", "settings.service_cache.set", |ds| {
            ds.settings().service_cache().set(Default::default());
        }),
        op!("deleteServiceCache", "settings.service_cache.reset", |ds| {
            ds.settings().service_cache().reset();
        }),
        op!("getDescribe", "settings.describe.get", |ds| {
            ds.settings().describe().get();
        }),
        op!("setDescribe", "settings.describe.set", |ds| {
            ds.settings().describe().set(Default::default());
        }),
        op!("deleteDescribe", "settings.describe.reset", |ds| {
            ds.settings().describe().reset();
        }),
        op!(
            "getAggregateErrors",
            "settings.aggregate_errors.get",
            |ds| {
                ds.settings().aggregate_errors().get();
            }
        ),
        op!(
            "setAggregateErrors",
            "settings.aggregate_errors.set",
            |ds| {
                ds.settings().aggregate_errors().set(Default::default());
            }
        ),
        op!(
            "deleteAggregateErrors",
            "settings.aggregate_errors.reset",
            |ds| {
                ds.settings().aggregate_errors().reset();
            }
        ),
        op!("runStoredQuery", "queries.run", |ds| {
            ds.queries().run("q", &BTreeMap::new(), &Default::default());
        }),
        op!("runStoredQueryPost", "queries.run", |ds| {
            ds.queries().run("q", &BTreeMap::new(), &Default::default());
        }),
        op!("gspGet", "dataset.dump_graph", |ds| {
            ds.dump_graph(
                oxrdf::GraphNameRef::DefaultGraph,
                Vec::new(),
                any::<sparkles::RdfSyntax>(),
            );
        }),
        op!("gspReadGet", "dataset.dump_graph", |ds| {
            ds.dump_graph(
                oxrdf::GraphNameRef::DefaultGraph,
                Vec::new(),
                any::<sparkles::RdfSyntax>(),
            );
        }),
        op!("directGraphGet", "dataset.dump_graph", |ds| {
            ds.dump_graph(
                oxrdf::GraphNameRef::DefaultGraph,
                Vec::new(),
                any::<sparkles::RdfSyntax>(),
            );
        }),
        op!("gspHead", "dataset.dump_graph", |ds| {
            ds.dump_graph(
                oxrdf::GraphNameRef::DefaultGraph,
                Vec::new(),
                any::<sparkles::RdfSyntax>(),
            );
        }),
        op!("gspReadHead", "dataset.dump_graph", |ds| {
            ds.dump_graph(
                oxrdf::GraphNameRef::DefaultGraph,
                Vec::new(),
                any::<sparkles::RdfSyntax>(),
            );
        }),
        op!("directGraphHead", "dataset.dump_graph", |ds| {
            ds.dump_graph(
                oxrdf::GraphNameRef::DefaultGraph,
                Vec::new(),
                any::<sparkles::RdfSyntax>(),
            );
        }),
        op!("datasetHead", "dataset.dump", |ds| {
            ds.dump(Vec::new(), any::<sparkles::RdfSyntax>());
        }),
        op!("gspPost", "dataset.load_sources_receipt", |ds| {
            ds.load_sources_receipt(Vec::new());
        }),
        op!("directGraphPost", "dataset.load_sources_receipt", |ds| {
            ds.load_sources_receipt(Vec::new());
        }),
        op!("upload", "dataset.load_sources_receipt", |ds| {
            ds.load_sources_receipt(Vec::new());
        }),
        op!("gspPut", "dataset.replace", |ds| {
            ds.replace(sparkles::store::ReplaceTarget::Default, &[]);
        }),
        op!("directGraphPut", "dataset.replace", |ds| {
            ds.replace(sparkles::store::ReplaceTarget::Default, &[]);
        }),
        op!("datasetPut", "dataset.replace", |ds| {
            ds.replace(sparkles::store::ReplaceTarget::All, &[]);
        }),
        op!("gspDelete", "graph.clear", |ds| {
            ds.default_graph().clear();
        }),
        op!("directGraphDelete", "graph.clear", |ds| {
            ds.default_graph().clear();
        }),
        op!("datasetDelete", "dataset.clear", |ds| {
            ds.clear();
        }),
        op!("patch", "dataset.apply_patch", |ds| {
            ds.apply_patch(&b""[..], false);
        }),
        op!("patchPost", "dataset.apply_patch", |ds| {
            ds.apply_patch(&b""[..], false);
        }),
        // -------------------------------------------------- history and snapshots
        op!("listCommits", "history.commits", |ds| {
            ds.history()
                .commits(sparkles::commit::CommitRange::Latest, 10);
        }),
        // runs the query at two states: the library reads each with `at`
        op!("sparqlDiff", "dataset.query_with", |ds| {
            ds.query_with("ASK {}", &Default::default());
        }),
        // the timeline buckets the same commit listing
        op!("commitTimeline", "history.commits", |ds| {
            ds.history()
                .commits(sparkles::commit::CommitRange::Latest, usize::MAX);
        }),
        op!("getCommit", "history.commit", |ds| {
            ds.history().commit(&sparkles::handles::CommitRef::Head);
        }),
        op!("getHistory", "history.status", |ds| {
            ds.history().status();
        }),
        op!("setHistory", "settings.retention.set", |ds| {
            ds.settings().retention().set(Default::default());
            ds.settings().change_log().set(Default::default());
        }),
        op!("listSnapshots", "snapshots.list", |ds| {
            ds.snapshots().list();
        }),
        op!("getSnapshot", "snapshots.get", |ds| {
            ds.snapshots().get("s");
        }),
        op!("createSnapshot", "snapshots.create", |ds| {
            ds.snapshots()
                .create("s", &sparkles::history::At::Head, &Default::default());
        }),
        op!("deleteSnapshot", "snapshots.delete", |ds| {
            ds.snapshots().delete("s");
        }),
        op!("rebaseSnapshot", "snapshots.rebase", |ds| {
            ds.snapshots().rebase("s", &Default::default());
        }),
        op!("rebuildSnapshotText", "snapshots.rebuild_text", |ds| {
            ds.snapshots().rebuild_text("s", &Default::default());
        }),
        op!("dropSnapshotText", "snapshots.drop_text", |ds| {
            ds.snapshots().drop_text("s");
        }),
        op!("diff", "history.diff", |ds| {
            ds.history().diff(
                &sparkles::history::At::Commit(1),
                &sparkles::history::At::Head,
                &Default::default(),
            );
        }),
        op!("changes", "history.changes", |ds| {
            ds.history().changes(0, &Default::default());
        }),
        op!("historyChanges", "history.query", |ds| {
            ds.history().query(&any());
        }),
        // --------------------------------------------------- branches and merges
        op!("listBranches", "branches.list", |ds| {
            ds.branches();
        }),
        op!("updateBranchSettings", "branches.settings", |ds| {
            ds.merge_exempt();
            ds.set_merge_exempt(&[]);
        }),
        op!("getBranch", "branches.get", |ds| {
            ds.branch_info("dev");
        }),
        op!("createBranch", "branches.create", |ds| {
            ds.create_branch("dev", &Default::default());
        }),
        op!("updateBranch", "branches.update", |ds| {
            ds.set_branch_protected("dev", true);
            ds.set_branch_note("dev", None);
            ds.rename_branch("dev", "work");
        }),
        op!("deleteBranch", "branches.delete", |ds| {
            ds.delete_branch("dev", false);
            ds.delete_branch_with("dev", &Default::default());
        }),
        op!("relinkBranch", "branches.relink", |ds| {
            ds.relink_branch("dev", &Default::default());
            ds.relink_branch_with("dev", &Default::default(), &Control::none());
        }),
        op!("previewMerge", "branches.preview_merge", |ds| {
            ds.preview_merge("dev", "main", &Default::default());
        }),
        op!("merge", "branches.merge", |ds| {
            ds.merge("dev", "main", &Default::default());
            ds.merge_with("dev", "main", &Default::default(), &Control::none());
        }),
        // The store holds proposal records. The server filters them by principal
        // and binds each review and merge to the authenticated approver (C31).
        server_only!("listMergeRequests", Credentials),
        server_only!("getMergeRequest", Credentials),
        server_only!("createMergeRequest", Credentials),
        server_only!("updateMergeRequest", Credentials),
        server_only!("reviewMergeRequest", Credentials),
        server_only!("mergeMergeRequest", Credentials),
        op!("previewRevert", "branches.preview_revert", |ds| {
            ds.preview_revert("main", 3, &Default::default());
        }),
        op!("revert", "branches.revert", |ds| {
            ds.revert("main", 3, &Default::default());
        }),
        op!("previewCherryPick", "branches.preview_cherry_pick", |ds| {
            ds.preview_cherry_pick("dev", 3, "main", &Default::default());
        }),
        op!("cherryPick", "branches.cherry_pick", |ds| {
            ds.cherry_pick("dev", 3, "main", &Default::default());
        }),
        op!("getCommitGraph", "branches.commit_graph", |ds| {
            ds.commit_graph(&Default::default());
        }),
        // ------------------------------------------------- required gate suites
        op!("getGate", "gate.get", |ds| {
            ds.store().required_suites("main");
            sparkles::gate::merge::read_suite(&ds.store().snapshot(), "urn:s", None);
        }),
        op!("setGate", "gate.set", |ds| {
            sparkles::gate::merge::require(ds.store(), "main", &[]);
        }),
        op!("listGateRuns", "gate.runs", |ds| {
            sparkles::gate::merge::runs(&ds.store().snapshot());
        }),
        // ----------------------------------------------------------- search indexes
        op!("getTextIndex", "indexes.text.status", |ds| {
            ds.indexes().text().status();
        }),
        op!("setTextIndex", "indexes.text.enable", |ds| {
            ds.indexes().text().enable(any());
        }),
        op!("deleteTextIndex", "indexes.text.disable", |ds| {
            ds.indexes().text().disable();
        }),
        op!("rebuildTextIndex", "indexes.text.rebuild", |ds| {
            ds.indexes().text().rebuild();
        }),
        op!("textSearch", "indexes.text.search", |ds| {
            ds.indexes().text().search(&Default::default());
        }),
        op!("textSearchPost", "indexes.text.search", |ds| {
            ds.indexes().text().search(&Default::default());
        }),
        op!("getVectorIndexes", "indexes.vector.list", |ds| {
            ds.indexes().vector().list();
        }),
        // the indexes a caller may project; the library has no caller to limit
        op!("listVectorProjections", "indexes.vector.list", |ds| {
            ds.indexes().vector().list();
        }),
        op!("getVectorIndex", "indexes.vector.get", |ds| {
            ds.indexes().vector().get("v");
        }),
        op!("putVectorIndex", "indexes.vector.put", |ds| {
            ds.indexes().vector().put("v", any());
        }),
        op!("deleteVectorIndex", "indexes.vector.drop", |ds| {
            ds.indexes().vector().drop("v");
        }),
        op!("rebuildVectorIndex", "indexes.vector.rebuild", |ds| {
            ds.indexes().vector().rebuild("v");
        }),
        op!("reembedVectorIndex", "indexes.vector.reembed", |ds| {
            ds.indexes().vector().reembed("v");
        }),
        op!("measureVectorRecall", "indexes.vector.recall", |ds| {
            ds.indexes().vector().recall("v", &Default::default());
        }),
        op!(
            "computeVectorProjection",
            "indexes.vector.projection",
            |ds| {
                ds.indexes()
                    .vector()
                    .projection("v", &Default::default(), &Control::none());
            }
        ),
        // the server keeps the last projections it computed; the library returns each one
        op!("getVectorProjection", "indexes.vector.projection", |ds| {
            ds.indexes()
                .vector()
                .projection("v", &Default::default(), &Control::none());
        }),
        op!("selectTemporal", "evidence.project_validity", |ds| {
            let view = any::<sparkles::access::PreparedView>();
            view.project_validity(ds.store(), &any(), any(), &[], &any(), &mut any());
        }),
        op!("getEvidenceSettings", "evidence.settings", |ds| {
            let _ = sparkles::evidence::settings(ds);
        }),
        op!("detachEvidenceGraph", "evidence.detach", |ds| {
            let _ = sparkles::evidence::detach(ds, &any::<String>());
        }),
        op!("reauthenticateEvidence", "evidence.reauthenticate", |ds| {
            let _ = sparkles::evidence::reauthenticate(ds, ds, &any(), &any(), &any());
        }),
        op!(
            "reconcileEvidenceProjection",
            "evidence.reconcile_projection",
            |ds| {
                let _ = sparkles::evidence::reconcile_projection(
                    ds,
                    ds,
                    "",
                    None,
                    &any(),
                    None,
                    &any(),
                );
            }
        ),
        op!("listEvidenceHolds", "evidence.holds", |ds| {
            let _ = sparkles::evidence::holds(ds);
        }),
        op!("acquireEvidenceHold", "evidence.acquire_hold", |ds| {
            let _ = sparkles::evidence::acquire_hold(ds, any(), &[]);
        }),
        op!("releaseEvidenceHold", "evidence.release_hold", |ds| {
            let _ = sparkles::evidence::release_hold(ds, any());
        }),
        op!("proposeClaims", "evidence.propose", |ds| {
            let _ =
                sparkles::evidence::propose(None, ds, ds, &any(), &any(), &mut |_, _| None, &any());
        }),
        op!("reviewClaims", "evidence.review", |ds| {
            let _ = sparkles::evidence::review(
                None,
                ds,
                ds,
                "",
                1,
                &[],
                &any(),
                &mut |_, _| None,
                &any(),
            );
        }),
        // ------------------------------------------------------------ durable jobs
        op!("getJobsSettings", "jobs.settings", |ds| {
            let _ = ds.jobs().settings();
        }),
        op!("putJobsSettings", "jobs.configure", |ds| {
            let _ = ds.jobs().configure(&any());
        }),
        op!("submitJob", "jobs.submit", |ds| {
            let _ = ds.jobs().submit(&any(), &any());
        }),
        op!("claimJob", "jobs.claim", |ds| {
            let _ = ds.jobs().claim(&[], &any());
        }),
        op!("renewJobLease", "jobs.renew", |ds| {
            let _ = ds.jobs().renew(any(), "", None, None, &any());
        }),
        op!("publishJob", "jobs.publish", |ds| {
            let _ = ds.jobs().publish(any(), "", &any(), &any());
        }),
        op!("failJob", "jobs.fail", |ds| {
            let _ = ds.jobs().fail(any(), "", &any(), None, &any());
        }),
        op!("cancelJob", "jobs.cancel", |ds| {
            let _ = ds.jobs().cancel(any(), &any());
        }),
        op!("retryJob", "jobs.retry", |ds| {
            let _ = ds.jobs().retry(any(), "", &any());
        }),
        op!("getJob", "jobs.get", |ds| {
            let _ = ds.jobs().get(any(), &any());
        }),
        op!("listJobs", "jobs.list", |ds| {
            let _ = ds.jobs().list(&any(), &any());
        }),
        op!("recoverJobs", "jobs.resume", |ds| {
            let _ = ds.jobs().resume(&[], &any());
        }),
        op!("listJobDeliveries", "jobs.deliveries", |ds| {
            let _ = ds.jobs().deliveries(None, 100, &any());
        }),
        op!("resolveJobDelivery", "jobs.resolve_delivery", |ds| {
            let _ = ds.jobs().resolve_delivery(any(), false, &any());
        }),
        op!("listRecurringJobs", "jobs.recurring", |ds| {
            let _ = ds.jobs().recurring(&any());
        }),
        op!("putRecurringJob", "jobs.put_recurring", |ds| {
            let _ = ds.jobs().put_recurring("daily", &any(), &any());
        }),
        op!("pauseRecurringJob", "jobs.pause_recurring", |ds| {
            let _ = ds.jobs().pause_recurring("daily", false, &any());
        }),
        op!("deleteRecurringJob", "jobs.delete_recurring", |ds| {
            let _ = ds.jobs().delete_recurring("daily", &any());
        }),
        op!("withdrawClaims", "evidence.withdraw", |ds| {
            let _ = sparkles::evidence::withdraw(ds, ds, &[], &any(), &mut |_, _| None, &any());
        }),
        op!("resolveEvidence", "evidence.resolve", |ds| {
            let _ = sparkles::evidence::resolve::Resolution::new(any())
                .and_then(|mut r| r.all(None, ds, ds, &[], &mut |_, _| None));
        }),
        op!("resolveIdentities", "evidence.resolve_entities", |ds| {
            let _ = sparkles::evidence::resolve_entities(ds, ds, "", &[], None, &any());
        }),
        op!(
            "rebuildIdentityMap",
            "evidence.rebuild_resolution_map",
            |ds| {
                let _ =
                    sparkles::evidence::rebuild_resolution_map(ds, ds, "", None, &any(), &any());
            }
        ),
        op!("listEvidenceDependents", "evidence.find_dependents", |ds| {
            let _ = sparkles::evidence::find_dependents(ds, ds, &[], false, None, &any());
        }),
        op!("getGeoIndex", "indexes.geo.status", |ds| {
            ds.indexes().geo().status();
        }),
        op!("setGeoIndex", "indexes.geo.enable", |ds| {
            ds.indexes().geo().enable(any());
        }),
        op!("deleteGeoIndex", "indexes.geo.disable", |ds| {
            ds.indexes().geo().disable();
        }),
        op!("rebuildGeoIndex", "indexes.geo.rebuild", |ds| {
            ds.indexes().geo().rebuild();
        }),
        op_if!("geo", "geoFeatures", "indexes.geo.features", |ds| {
            ds.indexes().geo().features(&any(), None);
        }),
        op_if!("geo", "convertGeometries", "geo.convert", |_| {
            sparkles::geo::convert::convert(&[]);
        }),
        // ----------------------------------------------------------------- ontology
        op_if!("ontology", "getOntology", "ontology.summary", |ds| {
            if let Ok(o) = ds.ontology().open(&any(), &any()) {
                o.summary();
            }
        }),
        op_if!("ontology", "getOntologyAxioms", "ontology.axioms", |ds| {
            if let Ok(o) = ds.ontology().open(&any(), &any()) {
                o.ontology.axiom_set();
                o.assertions(&any(), |_, _, _| Ok(true));
            }
        }),
        op_if!(
            "ontology",
            "listOntologyEntities",
            "ontology.entities",
            |ds| {
                if let Ok(o) = ds.ontology().open(&any(), &any()) {
                    o.ontology.entities(any());
                }
            }
        ),
        op_if!("ontology", "getOntologyEntity", "ontology.entity", |ds| {
            if let Ok(o) = ds.ontology().open(&any(), &any()) {
                o.entity(any(), "i", &any());
                o.ontology.super_classes(sparkles::owl::Class::new("c"));
                o.instances(&any(), &any(), |_, _| Ok(true));
                o.types_of(&any(), &any(), |_, _| Ok(true));
                o.equalities(&any(), &any(), |_, _| Ok(true));
                o.property_assertions(&any(), &any(), |_, _| Ok(true));
            }
        }),
        op_if!("ontology", "checkOntology", "ontology.check", |ds| {
            ds.ontology().check(&any(), &any(), &any());
        }),
        op_if!("ontology", "editOntology", "ontology.edit", |ds| {
            ds.ontology().edit(&any(), &any(), &any());
        }),
        op_if!(
            "ontology",
            "removeOntologyEntity",
            "ontology.remove_entity",
            |ds| {
                ds.ontology().remove_entity(&any(), "i", &any());
            }
        ),
        op_if!("ontology", "classifyOntology", "ontology.classify", |ds| {
            ds.ontology().classify(&any(), &any(), &any());
        }),
        op_if!(
            "ontology",
            "keptClassification",
            "ontology.kept_classification",
            |ds| {
                ds.ontology().kept_classification(&any(), &any(), &any());
            }
        ),
        op_if!("ontology", "parseManchester", "ontology.parse", |ds| {
            if let Ok(o) = ds.ontology().open(&any(), &any()) {
                let _ = ds.ontology().parse_manchester(
                    &o,
                    "",
                    sparkles::owl::manchester::What::ClassExpression,
                    &any(),
                );
            }
        }),
        op_if!("ontology", "dlQueryOntology", "ontology.dl_query", |ds| {
            let _ = ds.ontology().dl_query(&any(), &any(), &any());
        }),
        op_if!(
            "ontology",
            "compileOntologyGuards",
            "ontology.shacl_guards",
            |ds| {
                let _ = ds.ontology().shacl_guards(&any(), &any(), &any());
            }
        ),
        op_if!(
            "ontology",
            "extractOntologyModule",
            "ontology.module",
            |ds| {
                let _ = ds.ontology().module(&any(), &any(), &any());
            }
        ),
        op_if!("ontology", "searchOntology", "ontology.search", |ds| {
            ds.ontology().search(&any(), &any(), &any());
        }),
        op_if!(
            "ontology",
            "ontologyHierarchy",
            "ontology.hierarchy",
            |ds| {
                ds.ontology().hierarchy(&any(), &any(), &any());
            }
        ),
        op_if!(
            "ontology",
            "ontologyIndividuals",
            "ontology.individuals",
            |ds| {
                ds.ontology().individuals(&any(), &any(), &any());
            }
        ),
        op_if!("ontology", "ontologyTerm", "ontology.term", |ds| {
            ds.ontology().term(&any(), &any(), &any());
        }),
        op_if!("ontology", "diffOntology", "ontology.diff", |ds| {
            ds.ontology().diff(
                &any(),
                &sparkles::history::At::Commit(1),
                &sparkles::history::At::Head,
                true,
                &any(),
            );
        }),
        op_if!(
            "ontology",
            "previewOntologyPatterns",
            "ontology.patterns.preview",
            |ds| {
                if let Ok(o) = ds.ontology().open(&any(), &any()) {
                    let v = sparkles::owl::manchester::Vocabulary::of_ontology(
                        &o.ontology,
                        std::collections::BTreeMap::<String, String>::new(),
                    );
                    let _ = sparkles::owl::patterns::evaluate("", any(), &any(), &v, &any());
                }
            }
        ),
        op_if!(
            "ontology",
            "applyOntologyPatterns",
            "ontology.patterns.apply",
            |ds| {
                let _ = ds.ontology().edit_from_head(
                    &any(),
                    None,
                    None,
                    &any(),
                    |_, _| {},
                    |o| {
                        let v = sparkles::owl::manchester::Vocabulary::of_ontology(
                            &o.ontology,
                            std::collections::BTreeMap::<String, String>::new(),
                        );
                        let _ = sparkles::owl::patterns::evaluate("", any(), &any(), &v, &any());
                        Ok::<_, ()>((any(), ()))
                    },
                );
            }
        ),
        // the import map (item 624) is a file of the server beside the dataset, like the
        // ingest and memory settings, and a fetch goes through the server's outbound
        // policy; a library caller passes the map's targets in `OntologyRequest`
        server_only!("getOntologyIriPolicy", Process),
        server_only!("getOntologyImportMap", Process),
        server_only!("patchOntologyImportMap", Process),
        // the automatic classification is a schedule of the server's built-in worker
        server_only!("getAutoClassification", Schedulers),
        server_only!("setAutoClassification", Schedulers),
        server_only!("clearAutoClassification", Schedulers),
        server_only!("loadOntologyImportCatalog", Process),
        server_only!("fetchOntologyImport", Process),
        // real-time co-editing presence and SSE rooms (item 629) live in the server's
        // in-memory CoeditHub across HTTP clients
        server_only!("getOntologyCoeditPresence", Process),
        server_only!("updateOntologyCoeditPresence", Process),
        server_only!("leaveOntologyCoeditPresence", Process),
        server_only!("streamOntologyCoedit", Process),
        // ------------------------------------------------------------------- schema
        op!("getSchema", "schema.report", |ds| {
            if let Ok(r) = ds.schema().report(&Default::default()) {
                r.summary("ds");
            }
        }),
        op!("listSchemaClasses", "schema.classes", |ds| {
            if let Ok(r) = ds.schema().report(&Default::default()) {
                r.classes();
            }
        }),
        op!("listSchemaPredicates", "schema.predicates", |ds| {
            if let Ok(r) = ds.schema().report(&Default::default()) {
                r.predicates();
            }
        }),
        op!("getSchemaConstraints", "schema.constraints", |ds| {
            ds.schema().constraints(&Default::default());
        }),
        op!("getSchemaDiff", "schema.diff", |ds| {
            ds.schema()
                .diff(&sparkles::history::At::Commit(1), &Default::default());
        }),
        op!("getClassProfiles", "schema.profiles", |ds| {
            ds.schema().profiles(&Default::default());
        }),
        op!("draftShapes", "schema.draft_shapes", |ds| {
            ds.schema().draft_shapes(&Default::default());
        }),
        // ------------------------------------------------ graph overview (U06)
        op!("getGraphGroups", "graph.groups", |ds| {
            ds.graph().groups(&any(), &Default::default());
        }),
        // ------------------------------------------------ facets (U11)
        op!("getGraphFacets", "graph.facets", |ds| {
            ds.graph().facets(&any(), &Default::default());
        }),
        // ------------------------------------------------ graph algorithms
        op!("runAlgorithm", "algorithms.run", |ds| {
            ds.algorithms().run(&any(), &Default::default());
        }),
        op!("exportAlgorithmProjection", "algorithms.export", |ds| {
            ds.algorithms().export(&any(), &Default::default());
            ds.algorithms()
                .export_of(ds.snapshot(), &any(), &Default::default());
        }),
        op!(
            "listAlgorithmProjections",
            "algorithms.projections.list",
            |ds| {
                ds.algorithms().projections().list();
            }
        ),
        op!(
            "getAlgorithmProjection",
            "algorithms.projections.get",
            |ds| {
                ds.algorithms().projections().get("p");
            }
        ),
        op!(
            "putAlgorithmProjection",
            "algorithms.projections.put",
            |ds| {
                ds.algorithms().projections().put("p", any(), None, None);
            }
        ),
        op!(
            "deleteAlgorithmProjection",
            "algorithms.projections.delete",
            |ds| {
                ds.algorithms().projections().delete("p", None);
            }
        ),
        // ------------------------------------------------ stored queries and GraphQL
        op!("listStoredQueries", "queries.list", |ds| {
            ds.queries().list();
        }),
        op!("getStoredQuery", "queries.get", |ds| {
            ds.queries().get("q", None);
        }),
        op!("putStoredQuery", "queries.put", |ds| {
            ds.queries().put("q", any(), any());
        }),
        op!("deleteStoredQuery", "queries.delete", |ds| {
            ds.queries().delete("q", None);
        }),
        op!("listStoredQueryVersions", "queries.versions", |ds| {
            ds.queries().versions("q");
        }),
        // ------------------------------------------------ stored mappings
        op!("listStoredMappings", "mappings.list", |ds| {
            ds.mappings().list();
        }),
        op!("getStoredMapping", "mappings.get", |ds| {
            ds.mappings().get("m", None);
        }),
        op!("putStoredMapping", "mappings.put", |ds| {
            ds.mappings().put("m", any(), any());
        }),
        op!("deleteStoredMapping", "mappings.delete", |ds| {
            ds.mappings().delete("m", None);
        }),
        op!("listStoredMappingVersions", "mappings.versions", |ds| {
            ds.mappings().versions("m");
        }),
        op!("runStoredMapping", "mappings.run", |ds| {
            ds.mappings()
                .run("m", None, &any(), &any(), false, &Default::default());
        }),
        // Dashboard definitions and viewer-scoped execution belong to the server.
        server_only!("listServerDashboards", Process),
        server_only!("getServerDashboard", Process),
        server_only!("putServerDashboard", Process),
        server_only!("deleteServerDashboard", Process),
        server_only!("listServerDashboardVersions", Process),
        server_only!("listDatasetDashboards", Process),
        server_only!("getDatasetDashboard", Process),
        server_only!("putDatasetDashboard", Process),
        server_only!("deleteDatasetDashboard", Process),
        server_only!("listDatasetDashboardVersions", Process),
        server_only!("validateDashboard", Process),
        server_only!("runDashboardTarget", Process),
        op!("explainView", "views.explain", |ds| {
            ds.views().explain("SELECT * WHERE { ?s ?p ?o }");
        }),
        // ------------------------------------------------ incremental views (F13)
        op!("listViews", "views.list", |ds| {
            ds.views().list();
        }),
        op!("getView", "views.get", |ds| {
            ds.views().get("v");
        }),
        op!("putView", "views.put", |ds| {
            ds.views().put("v", any());
        }),
        op!("deleteView", "views.delete", |ds| {
            ds.views().delete_with("v", true);
        }),
        op!("listViewGraphs", "views.graphs", |ds| {
            ds.views().graphs();
        }),
        op!("declassifyViewGraph", "views.declassify_graph", |ds| {
            ds.views().declassify_graph("urn:g");
        }),
        op!("rebuildView", "views.rebuild", |ds| {
            ds.views().rebuild("v");
        }),
        op!("liveQuery", "live", |ds| {
            ds.live("q", &Default::default());
        }),
        op!("liveQueryWebSocket", "live", |ds| {
            ds.live("q", &Default::default());
        }),
        op_if!("cypher", "getCypherSettings", "cypher.settings", |ds| {
            ds.cypher().settings();
        }),
        op_if!("cypher", "putCypherSettings", "cypher.set_settings", |ds| {
            ds.cypher().set_settings(any());
        }),
        op_if!("cypher", "cypherGet", "cypher.query", |ds| {
            ds.cypher().query("q", &any(), &Default::default());
        }),
        op_if!("cypher", "cypherPost", "cypher.query", |ds| {
            ds.cypher().query("q", &any(), &Default::default());
        }),
        op_if!("graphql", "getGraphqlConfig", "graphql.config.get", |ds| {
            ds.graphql().get(None);
        }),
        op_if!("graphql", "putGraphqlConfig", "graphql.put", |ds| {
            ds.graphql().put(any(), any());
        }),
        op_if!(
            "graphql",
            "deleteGraphqlConfig",
            "graphql.config.reset",
            |ds| {
                ds.graphql().reset(None);
            }
        ),
        op_if!("graphql", "listGraphqlVersions", "graphql.versions", |ds| {
            ds.graphql().versions();
        }),
        op_if!("graphql", "draftGraphqlSchema", "graphql.draft", |ds| {
            ds.graphql().draft("ds", Default::default());
        }),
        op_if!("graphql", "graphqlGet", "graphql.execute", |ds| {
            ds.graphql().execute(&any(), &Default::default());
        }),
        op_if!("graphql", "graphqlPost", "graphql.execute", |ds| {
            ds.graphql().execute(&any(), &Default::default());
        }),
        op_if!("graphql", "graphqlApiSchema", "graphql.sdl", |ds| {
            ds.graphql().sdl();
        }),
        // ------------------------------------------------- reasoning and validation
        op_if!("reasoning", "reason", "reasoning.run_with", |ds| {
            ds.reasoning()
                .run_with(&Default::default(), &Control::none());
        }),
        op!("getReasoning", "reasoning.status", |ds| {
            ds.reasoning().status();
        }),
        op_if!("reasoning", "clearReasoning", "reasoning.clear", |ds| {
            ds.reasoning().clear();
        }),
        op_if!(
            "reasoning",
            "reasoningDiagnostics",
            "reasoning.diagnostics",
            |ds| {
                ds.reasoning().diagnostics(&any());
            }
        ),
        op_if!("reasoning", "entailmentDiff", "reasoning.diff", |ds| {
            ds.reasoning().diff(&any());
        }),
        op_if!("reasoning", "justifyFinding", "reasoning.justify", |ds| {
            ds.reasoning().justify(&any());
        }),
        op!("explainInference", "reasoning.explain", |ds| {
            ds.reasoning().explain(&any());
        }),
        op!("getQueryReasoning", "reasoning.query.get", |ds| {
            ds.query_reasoning();
        }),
        op!("setQueryReasoning", "reasoning.query.set", |ds| {
            let _ = ds.set_query_reasoning(Some(sparkles::reasoning::QuerySetting::default()));
        }),
        op!("clearQueryReasoning", "reasoning.query.clear", |ds| {
            let _ = ds.set_query_reasoning(None);
        }),
        op!("getRdfs", "reasoning.rdfs.get", |ds| {
            ds.reasoning().rdfs().get();
        }),
        op!("setRdfs", "reasoning.rdfs.set", |ds| {
            ds.reasoning()
                .rdfs()
                .set(sparkles::reasoning::rdfs::NewSchema::Graph(
                    "default".into(),
                ));
        }),
        op!("deleteRdfs", "reasoning.rdfs.reset", |ds| {
            ds.reasoning().rdfs().reset();
        }),
        server_only!("setAutoReasoning", Schedulers),
        server_only!("clearAutoReasoning", Schedulers),
        op!("getWriteValidation", "validation.guard.get", |ds| {
            ds.validation().guard().get();
        }),
        op_if!(
            "shacl",
            "setWriteValidation",
            "validation.guard.set",
            |ds| {
                ds.validation().guard().set_shacl(any());
            }
        ),
        op!("deleteWriteValidation", "validation.guard.reset", |ds| {
            ds.validation().guard().reset();
        }),
        op!("getValidationTimeline", "validation.guard.quality", |ds| {
            let record = ds
                .validation()
                .guard()
                .get()
                .unwrap()
                .quality(any())
                .unwrap()
                .reader()
                .unwrap();
            record.timeline(&any(), &|_| Ok(()));
        }),
        op!("getValidationResults", "validation.guard.quality", |ds| {
            ds.validation()
                .guard()
                .get()
                .unwrap()
                .quality(any())
                .unwrap()
                .head(any(), |_| true);
        }),
        op!("queryValidationResults", "validation.guard.quality", |ds| {
            ds.validation()
                .guard()
                .get()
                .unwrap()
                .quality(any())
                .unwrap()
                .head(any(), |_| true);
        }),
        server_only!("backfillValidation", Tasks),
        server_only!("findIntroducingCommits", Tasks),
        op_if!("shacl", "shacl", "validation.shacl", |ds| {
            ds.validation().shacl(&any(), &any());
        }),
        op_if!("shex", "shex", "validation.shex", |ds| {
            ds.validation().shex(&any(), &any(), &any());
        }),
        // -------------------------------------------------------- editing forms (U02)
        op_if!("shacl", "getForm", "forms.model", |ds| {
            ds.forms().model(&any(), &any());
        }),
        op_if!("shacl", "checkForm", "forms.check", |ds| {
            ds.forms().check(&any(), &any());
        }),
        op_if!("shacl", "saveForm", "forms.save", |ds| {
            ds.forms().save(&any(), &any());
        }),
        op!("getSkosShapes", "skos.shapes", |_| {
            let _ = sparkles::skos::SHAPES;
        }),
        // ------------------------------------------------------------------ backups
        op!("backupNquads", "dataset.backup", |ds| {
            ds.backup("backups");
        }),
        op_if!("backup", "listDatasetBackups", "backups.list", |ds| {
            ds.backups(&any()).list(&Default::default());
        }),
        op_if!("backup", "getBackup", "backups.get", |ds| {
            ds.backups(&any()).get("b");
        }),
        op_if!("backup", "createBackup", "backups.create_with", |ds| {
            ds.backups(&any()).create_with(&any(), &Control::none());
        }),
        op_if!("backup", "deleteBackup", "backups.delete", |ds| {
            ds.backups(&any()).delete("b");
        }),
        op_if!("backup", "verifyBackup", "backups.verify_with", |ds| {
            ds.backups(&any())
                .verify_with("b", &any(), &Control::none());
        }),
        op_if!("backup", "restoreBackup", "catalog.restore", |_| {
            any::<sparkles::Catalog>().restore(&any(), "b", &any(), &Control::none());
        }),
        op_if!("backup", "listRepositories", "repositories.list", |_| {
            any::<sparkles::Catalog>().repositories().unwrap().list();
        }),
        op_if!("backup", "getRepository", "repositories.get", |_| {
            any::<sparkles::Catalog>().repositories().unwrap().get("r");
        }),
        op_if!("backup", "createRepository", "repositories.add", |_| {
            any::<sparkles::Catalog>()
                .repositories()
                .unwrap()
                .add(any());
        }),
        op_if!("backup", "updateRepository", "repositories.update", |_| {
            any::<sparkles::Catalog>()
                .repositories()
                .unwrap()
                .update("r", any());
        }),
        op_if!("backup", "deleteRepository", "repositories.remove", |_| {
            any::<sparkles::Catalog>()
                .repositories()
                .unwrap()
                .remove("r");
        }),
        op_if!(
            "backup",
            "listRepositoryBackups",
            "backup.repository.list",
            |_| {
                sparkles::backup::blocking(&any()).list(&Default::default());
            }
        ),
        op_if!(
            "backup",
            "createBackupRun",
            "backup.repository.create_run",
            |_| {
                drop(any::<sparkles::backup::Repository>().create_run(any(), None, &any()));
            }
        ),
        op_if!(
            "backup",
            "createServerBackup",
            "backup.repository.create_run",
            |_| {
                drop(any::<sparkles::backup::Repository>().create_run(any(), Some(any()), &any()));
            }
        ),
        op_if!(
            "backup",
            "copyRepository",
            "backup.repository.copy_to",
            |_| {
                drop(any::<sparkles::backup::Repository>().copy_to(&any(), &any()));
            }
        ),
        op_if!(
            "backup",
            "collectRepository",
            "backup.repository.gc",
            |_| {
                sparkles::backup::blocking(&any()).gc(&any());
            }
        ),
        op_if!(
            "backup",
            "listRepositoryLocks",
            "backup.repository.locks",
            |_| {
                sparkles::backup::blocking(&any()).locks();
            }
        ),
        op_if!(
            "backup",
            "breakRepositoryLock",
            "backup.repository.break_lock",
            |_| {
                sparkles::backup::blocking(&any()).break_lock("l");
            }
        ),
        op_if!(
            "backup",
            "exportProtectedVersions",
            "backup.repository.protected_versions",
            |_| {
                drop(any::<sparkles::backup::Repository>().protected_versions("b", &any()));
            }
        ),
        op_if!(
            "backup",
            "checkProtectedVersions",
            "backup.inventory.check_visibility",
            |_| {
                drop(any::<sparkles::backup::ProtectedVersions>().check_visibility(&any(), &any()));
            }
        ),
        op_if!(
            "backup",
            "restoreProtectedVersions",
            "backup.repository.restore_protected",
            |_| {
                drop(any::<sparkles::backup::Repository>().restore_protected(
                    &any(),
                    std::path::Path::new("tmp"),
                    &any(),
                ));
            }
        ),
        op_if!("backup", "testRepository", "backup.repository.test", |_| {
            sparkles::backup::blocking(&any()).test();
        }),
        op_if!(
            "backup",
            "verifyRepository",
            "backup.repository.verify",
            |_| {
                sparkles::backup::blocking(&any()).verify(&[], &any());
            }
        ),
        op_if!(
            "backup",
            "previewSchedule",
            "backup.policy.next_runs",
            |_| {
                sparkles::backup::policy::next_runs(&any(), any(), any(), 5);
            }
        ),
        op_if!("backup", "runPolicy", "catalog.run_policy", |_| {
            any::<sparkles::Catalog>().run_policy(&any(), &Control::none());
        }),
        op_if!(
            "backup",
            "applyRetention",
            "catalog.apply_retention",
            |_| {
                any::<sparkles::Catalog>().apply_retention(&any(), true);
            }
        ),
        server_only!("listPolicies", Schedulers),
        server_only!("getPolicy", Schedulers),
        server_only!("createPolicy", Schedulers),
        server_only!("updatePolicy", Schedulers),
        server_only!("deletePolicy", Schedulers),
        server_only!("listPolicyRuns", Schedulers),
        // ------------------------------------------------------------------- git sync
        // The server's git-sync dispatcher runs durable `git-import` jobs. The step it
        // takes is `Dataset::import_git_ref`, and the webhook checks a caller's HMAC.
        server_only!("getGitSyncConfig", Schedulers),
        server_only!("putGitSyncConfig", Schedulers),
        server_only!("triggerGitSync", Schedulers),
        server_only!("getGitSyncRun", Schedulers),
        server_only!("gitSyncWebhook", Credentials),
        // -------------------------------------------------------- stateless utilities
        op!("validateQuery", "sparql.parse_query", |_| {
            sparkles::sparql::parse_query("ASK {}", None, &[]);
        }),
        op!("validateQueryPost", "sparql.parse_query", |_| {
            sparkles::sparql::parse_query("ASK {}", None, &[]);
        }),
        op!("validateUpdate", "sparql.parse_update", |_| {
            sparkles::sparql::update::parse_update("CLEAR DEFAULT", &Default::default());
        }),
        op!("validateUpdatePost", "sparql.parse_update", |_| {
            sparkles::sparql::update::parse_update("CLEAR DEFAULT", &Default::default());
        }),
        op!("validateData", "io.check_data", |_| {
            sparkles::io::check_data(any(), "", None);
        }),
        op!("validateDataPost", "io.check_data", |_| {
            sparkles::io::check_data(any(), "", None);
        }),
        op!("validateIri", "terms.check_iri", |_| {
            sparkles::terms::check_iri("http://ex.org/");
        }),
        op!("validateIriPost", "terms.check_iri", |_| {
            sparkles::terms::check_iri("http://ex.org/");
        }),
        op!("validateLangtag", "terms.check_langtag", |_| {
            sparkles::terms::check_langtag("en");
        }),
        op!("validateLangtagPost", "terms.check_langtag", |_| {
            sparkles::terms::check_langtag("en");
        }),
        op_if!("fmt", "format", "fmt.format", |_| {
            sparkles::fmt::format("", any(), &any());
        }),
        op_if!("fmt", "lint", "fmt.lint", |_| {
            sparkles::fmt::lint("", any(), &any());
        }),
        // ---------------------------------------------------------------- server only
        server_only!("login", Credentials),
        server_only!("logout", Credentials),
        server_only!("authConfig", Credentials),
        server_only!("whoami", Credentials),
        server_only!("tokenGrant", Credentials),
        server_only!("authorizeCli", Credentials),
        server_only!("deviceAuthorization", Credentials),
        server_only!("getDeviceLogin", Credentials),
        server_only!("approveDeviceLogin", Credentials),
        server_only!("denyDeviceLogin", Credentials),
        server_only!("oidcLogin", Credentials),
        server_only!("oidcCallback", Credentials),
        server_only!("oidcBackchannelLogout", Credentials),
        server_only!("oidcFrontchannelLogout", Credentials),
        server_only!("listTokens", Credentials),
        server_only!("createToken", Credentials),
        server_only!("revokeToken", Credentials),
        server_only!("revokeOwnerTokens", Credentials),
        server_only!("listRunningQueries", Process),
        server_only!("getRunningQuery", Process),
        server_only!("cancelRunningQuery", Process),
        server_only!("listTasks", Tasks),
        server_only!("getTask", Tasks),
        server_only!("cancelTask", Tasks),
        server_only!("fusekiStats", Process),
        server_only!("fusekiStatsPost", Process),
        server_only!("mcpPost", Mcp),
        server_only!("mcpStream", Mcp),
        server_only!("mcpEndSession", Mcp),
        // RFC 9728 metadata of `/$/mcp` as an OAuth protected resource
        server_only!("oauthProtectedResource", Credentials),
        server_only!("oauthProtectedResourceMcp", Credentials),
        // C18: the MCP tools over HTTP, and the server's model and assistant settings
        server_only!("checkQuery", Mcp),
        server_only!("linkEntities", Mcp),
        server_only!("shapeTemplate", Mcp),
        server_only!("entityTimeline", Mcp),
        server_only!("ingestEpisode", Mcp),
        server_only!("recallFacts", Mcp),
        server_only!("diagnoseQuery", Mcp),
        server_only!("assertFacts", Mcp),
        server_only!("registerSource", Mcp),
        server_only!("listSources", Mcp),
        server_only!("memoryBrief", Mcp),
        // C18 Phase 3: the review inbox and its actions run the memory tools; ingest
        // profiles live beside the dataset like the memory settings
        server_only!("getMemoryInbox", Mcp),
        server_only!("getBranchReview", Mcp),
        server_only!("promoteFacts", Mcp),
        server_only!("rejectFacts", Mcp),
        server_only!("relinkEntity", Mcp),
        server_only!("editFact", Mcp),
        // C18 Phase 5: consolidation and retention run as tasks of the server process
        server_only!("startConsolidation", Process),
        server_only!("startRetention", Process),
        server_only!("getMaintenance", Process),
        server_only!("listIngestProfiles", Process),
        server_only!("getIngestProfile", Process),
        server_only!("putIngestProfile", Process),
        server_only!("deleteIngestProfile", Process),
        // C18 Phase 4: ingestion runs as a task of the server process, with its providers
        server_only!("startIngest", Process),
        server_only!("listIngestTasks", Process),
        server_only!("getIngestTask", Process),
        server_only!("cancelIngestTask", Process),
        server_only!("confirmIngestTask", Process),
        server_only!("approveIngestTask", Process),
        server_only!("listModelProviders", Process),
        server_only!("testModelProvider", Process),
        server_only!("getMemorySettings", Process),
        server_only!("listSuggestions", Process),
        server_only!("suggestExample", Process),
        server_only!("deleteSuggestion", Process),
        server_only!("askQuestion", Mcp),
        server_only!("explainQuery", Mcp),
        server_only!("getAssistantSettings", Process),
        // GraphRAG community reports (C22): model calls, budgets and task state
        server_only!("getGraphrag", Process),
        server_only!("buildGraphrag", Tasks),
        server_only!("refreshGraphrag", Tasks),
        server_only!("confirmGraphrag", Tasks),
        server_only!("listCommunities", Process),
        server_only!("getCommunity", Process),
        server_only!("listCommunityMemberships", Process),
        server_only!("reviewCommunityReport", Process),
        server_only!("migrateGraphrag", Process),
        // C19: the layered settings come from the server's settings file
        server_only!("getSettingsStatus", Process),
        server_only!("getDatasetSettings", Process),
        server_only!("getSettings", Process),
        server_only!("getSettingsHistory", Process),
        server_only!("patchSettings", Process),
        server_only!("putSettings", Process),
        server_only!("resetSettings", Process),
        // C19 §11: the server's model configuration and the keys of its providers
        server_only!("getServerSettings", Process),
        server_only!("patchServerSettings", Process),
        server_only!("putServerSettings", Process),
        server_only!("resetServerSettings", Process),
        server_only!("listSecrets", Process),
        server_only!("rotateSecrets", Process),
        server_only!("putRotateSecret", Process),
        server_only!("deleteRotateSecret", Process),
        server_only!("putSecret", Process),
        server_only!("deleteSecret", Process),
        // C21: outbound notifications are a server-wide settings kind with its own worker
        server_only!("getNotifications", Process),
        server_only!("testNotification", Process),
        // U12 watches: a file of the server's data directory, kept per principal and
        // followed by the server's own thread
        server_only!("listWatches", Process),
        server_only!("createWatch", Process),
        server_only!("deleteWatch", Process),
        server_only!("listWatchMatches", Process),
        // U12 vocabulary governance and change requests (item 627): kept in
        // `<dataDir>/governance.json` per authenticated principal and role
        server_only!("listVocabularies", Process),
        server_only!("getVocabulary", Process),
        server_only!("putVocabulary", Process),
        server_only!("deleteVocabulary", Process),
        server_only!("listChangeRequests", Process),
        server_only!("createChangeRequest", Process),
        server_only!("getChangeRequest", Process),
        server_only!("updateChangeRequest", Process),
        server_only!("reviewChangeRequest", Process),
        server_only!("mergeChangeRequest", Process),
        server_only!("markWatchSeen", Process),
        // C30: the resource catalog is a file of the server's data directory, and its
        // header read and install act on the server's datasets through their HTTP state
        server_only!("listResources", Process),
        server_only!("createResource", Process),
        server_only!("getResource", Process),
        server_only!("replaceResource", Process),
        server_only!("deleteResource", Process),
        server_only!("addResourceVersion", Process),
        server_only!("deleteResourceVersion", Process),
        server_only!("acceptResourceTerms", Process),
        server_only!("withdrawResourceTerms", Process),
        server_only!("getResourceLicense", Process),
        server_only!("getResourceNotice", Process),
        server_only!("getVocabularyHeader", Process),
        server_only!("getVocabularyRecipes", Process),
        server_only!("installVocabularyPrefixes", Process),
        server_only!("listCatalogSources", Process),
        server_only!("planCatalogLoad", Process),
        server_only!("harvestCatalogSources", Process),
        server_only!("probeCatalogSources", Process),
        server_only!("listCatalogRegistries", Process),
        server_only!("loadCatalogSources", Process),
        server_only!("getSourceLoadManifest", Process),
        server_only!("reloadCatalogSources", Process),
        server_only!("getCatalogRecipe", Process),
        server_only!("getSourceImportLock", Process),
        server_only!("checkSourceImportLock", Process),
        server_only!("proposeVocabularyLock", Process),
        server_only!("installVocabularyBundle", Process),
        server_only!("mintVocabularyIri", Process),
        server_only!("getSourceGrants", Process),
        server_only!("getResourceUsage", Process),
        server_only!("checkResource", Process),
        server_only!("getResourceSchedule", Process),
        server_only!("replaceResourceSchedule", Process),
        server_only!("fetchResourceVersion", Process),
        server_only!("pinResourceVersion", Process),
        server_only!("mirrorResourceVersion", Process),
        server_only!("retireResourceVersion", Process),
        server_only!("getSourceStorage", Process),
        server_only!("replaceSourceGrants", Process),
        // C32: linked-data publishing serves HTTP content negotiation, 303 redirects,
        // HTML/RDF documentation, catalog search and the OLS4 REST subset over the server
        server_only!("resolveLinkedData", Process),
        server_only!("getLinkedDataDocument", Process),
        server_only!("resolveHostedNamespace", Process),
        server_only!("resolveHostedNamespaceSlash", Process),
        server_only!("resolveHostedTerm", Process),
        server_only!("getCatalogDocumentation", Process),
        server_only!("searchCatalogTerms", Process),
        server_only!("getOntologyDocumentation", Process),
        server_only!("getOlsIndex", Process),
        server_only!("listOlsOntologies", Process),
        server_only!("getOlsOntology", Process),
        server_only!("listOlsTerms", Process),
        server_only!("getOlsTerm", Process),
        server_only!("getOlsTermRelations", Process),
        server_only!("searchOlsTerms", Process),
        server_only!("selectOlsTerms", Process),
        server_only!("suggestOlsTerms", Process),
        server_only!("listAsks", Process),
        server_only!("deleteAsks", Process),
        server_only!("askFeedback", Process),
        server_only!("modelUsage", Process),
        server_only!("ping", Process),
        server_only!("pingPost", Process),
        server_only!("getServer", Process),
        server_only!("getServerInstances", Process),
        server_only!("getServerPost", Process),
        server_only!("metrics", Process),
        server_only!("serverMemory", Process),
        server_only!("ready", Process),
        server_only!("readyDataset", Process),
        // F10 Phase 2a: server-to-server replication protocol, follower runtime, and role health probes
        server_only!("healthPrimary", Process),
        server_only!("healthRead", Process),
        server_only!("healthReplica", Process),
        server_only!("getReplicationStatus", Process),
        server_only!("getTiering", Schedulers),
        server_only!("createReplicationCapture", Process),
        server_only!("deleteReplicationCapture", Process),
        server_only!("getReplicationCapture", Process),
        server_only!("downloadReplicationCapturePiece", Process),
        server_only!("streamReplicationCommits", Process),
        server_only!("demoteDataset", Process),
        server_only!("followPrimary", Process),
        server_only!("pauseReplica", Process),
        server_only!("promoteReplica", Process),
        server_only!("reseedReplica", Process),
        server_only!("resumeReplica", Process),
        server_only!("getReplicationSettings", Process),
        server_only!("openapiJson", Process),
        server_only!("openapiYaml", Process),
    ]
}

/// Some library calls share one wire ID and some have several protocol bindings.
/// All underlying calls are still checked by the binding inventory.
fn operations_by_id() -> BTreeMap<&'static str, Vec<Entry>> {
    let mut calls = BTreeMap::new();
    for (id, entry) in entries() {
        assert!(
            calls.insert(id, vec![entry]).is_none(),
            "duplicate call {id}"
        );
    }
    for (id, source) in [
        ("nativeAddPrefix", "addPrefix"),
        ("nativeBackupNquads", "backupNquads"),
        ("nativeCompactDataset", "compactDataset"),
        ("nativeCreateDataset", "createDataset"),
        ("nativeDeleteDataset", "deleteDataset"),
        ("nativeDeletePrefix", "deletePrefix"),
        ("nativeFusekiStats", "fusekiStats"),
        ("nativeGetDataset", "getDataset"),
        ("nativeGetDatasetStats", "getDatasetStats"),
        ("nativeGetPrefixes", "getPrefixes"),
        ("nativeGetServer", "getServer"),
        ("nativeGetTask", "getTask"),
        ("nativeGspDelete", "gspDelete"),
        ("nativeGspGet", "gspGet"),
        ("nativeGspHead", "gspHead"),
        ("nativeGspPost", "gspPost"),
        ("nativeGspPut", "gspPut"),
        ("nativeListBackupFiles", "listBackupFiles"),
        ("nativeListDatasets", "listDatasets"),
        ("nativeListTasks", "listTasks"),
        ("nativeMetrics", "metrics"),
        ("nativePatch", "patch"),
        ("nativePatchPost", "patchPost"),
        ("nativePing", "ping"),
        ("nativePutPrefix", "putPrefix"),
        ("nativeShacl", "shacl"),
        ("nativeSparqlQueryGet", "sparqlQueryGet"),
        ("nativeSparqlQueryPost", "sparqlQueryPost"),
        ("nativeUpdate", "update"),
        ("nativeUpload", "upload"),
        ("nativeValidateData", "validateData"),
        ("nativeValidateDataPost", "validateDataPost"),
        ("nativeValidateIri", "validateIri"),
        ("nativeValidateIriPost", "validateIriPost"),
        ("nativeValidateLangtag", "validateLangtag"),
        ("nativeValidateLangtagPost", "validateLangtagPost"),
        ("nativeValidateQuery", "validateQuery"),
        ("nativeValidateQueryPost", "validateQueryPost"),
        ("nativeValidateUpdate", "validateUpdate"),
        ("nativeValidateUpdatePost", "validateUpdatePost"),
        ("fusekiBackupDump", "backupNquads"),
        ("fusekiStatus", "getServer"),
    ] {
        let entry = calls[source].clone();
        assert!(calls.insert(id, entry).is_none(), "duplicate binding {id}");
    }
    let rename = calls.remove("renameDataset").unwrap();
    assert!(calls.insert("updateDataset", rename).is_none());
    for (id, source) in [
        ("cherryPick", "previewCherryPick"),
        ("merge", "previewMerge"),
        ("revert", "previewRevert"),
        ("getSettings", "getAggregateErrors"),
        ("getSettings", "getAllPrefixes"),
        ("getSettings", "getAssistantSettings"),
        ("getSettings", "getAutoClassification"),
        ("getSettings", "getCompaction"),
        ("getSettings", "getCypherSettings"),
        ("getSettings", "getDescribe"),
        ("getSettings", "getEvidenceSettings"),
        ("getSettings", "getGitSyncConfig"),
        ("getSettings", "getHistory"),
        ("getSettings", "getJobsSettings"),
        ("getSettings", "getMemorySettings"),
        ("getSettings", "getQueryReasoning"),
        ("getSettings", "getQuota"),
        ("getSettings", "getRdfs"),
        ("getSettings", "getReplicationSettings"),
        ("getSettings", "getServiceCache"),
        ("getSettings", "getWriteValidation"),
        ("putSettings", "putCypherSettings"),
        ("putSettings", "putGitSyncConfig"),
        ("putSettings", "putJobsSettings"),
        ("putSettings", "setAggregateErrors"),
        ("putSettings", "setAutoClassification"),
        ("putSettings", "setAutoReasoning"),
        ("putSettings", "setCompaction"),
        ("putSettings", "setDescribe"),
        ("putSettings", "setHistory"),
        ("putSettings", "setQueryReasoning"),
        ("putSettings", "setQuota"),
        ("putSettings", "setRdfs"),
        ("putSettings", "setServiceCache"),
        ("putSettings", "setWriteValidation"),
        ("resetSettings", "clearAutoClassification"),
        ("resetSettings", "clearAutoReasoning"),
        ("resetSettings", "clearQueryReasoning"),
        ("resetSettings", "deleteAggregateErrors"),
        ("resetSettings", "deleteCompaction"),
        ("resetSettings", "deleteDescribe"),
        ("resetSettings", "deleteQuota"),
        ("resetSettings", "deleteRdfs"),
        ("resetSettings", "deleteServiceCache"),
        ("resetSettings", "deleteWriteValidation"),
    ] {
        let extra = calls.remove(source).unwrap();
        calls.get_mut(id).unwrap().extend(extra);
    }
    calls
}

/// `(operationId, method, path)` of every operation in `docs/openapi.json`.
fn operations() -> Vec<(String, String, String)> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/openapi.json");
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).expect("docs/openapi.json")).unwrap();
    let mut out = Vec::new();
    for (p, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            if let Some(id) = op.get("operationId").and_then(|v| v.as_str()) {
                out.push((id.to_string(), method.to_uppercase(), p.clone()));
            }
        }
    }
    out
}

#[test]
fn graph_store_licence_policy_is_part_of_the_http_contract() {
    let doc: serde_json::Value =
        serde_json::from_str(include_str!("../../../../docs/openapi.json")).unwrap();
    let parameter = &doc["components"]["parameters"]["licensePolicy"];
    assert_eq!(parameter["name"], "Sparkles-License-Policy");
    assert_eq!(parameter["schema"]["enum"], serde_json::json!(["enforce"]));
    for route in ["/{ds}/data", "/{ds}/get", "/{ds}/{graph}"] {
        for method in ["get", "head"] {
            let operation = &doc["paths"][route][method];
            assert!(
                operation["parameters"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|param| { param["$ref"] == "#/components/parameters/licensePolicy" }),
                "{method} {route}"
            );
            assert!(!operation["responses"]["403"].is_null(), "{method} {route}");
        }
    }
    assert_eq!(
        doc["components"]["responses"]["GraphRead"]["headers"]["Sparkles-License-Warning"]["schema"]
            ["enum"],
        serde_json::json!(["license-policy-warning"]),
    );
}

#[test]
fn every_operation_maps_to_a_library_call_or_a_reason() {
    let seen = operations_by_id();
    let mut problems = Vec::new();
    let ops = operations();
    for (id, method, path) in &ops {
        if !seen.contains_key(id.as_str()) {
            problems.push(format!(
                "operation `{id}` (`{method} {path}`) has no entry in `crates/sparkles/tests/integration/parity.rs`. Map it with `op!` to the library call that performs it, or mark it `server_only!` with a reason from §6 of spec P06."
            ));
        }
    }
    for id in seen.keys() {
        if !ops.iter().any(|(o, _, _)| o == id) {
            problems.push(format!(
                "`parity.rs` maps `{id}`, which `docs/openapi.json` does not describe. Remove the entry or rename it."
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Check return types as well as the call shapes in the operation table.
#[test]
fn embedded_facade_signatures() {
    use sparkles::{
        QueryResult, Result, Solutions, sparql::QueryOptions, sparql::update::UpdateStats,
    };
    let _: fn() -> Dataset = Dataset::memory;
    let _: fn(&Dataset, &str) -> Result<QueryResult> = Dataset::query;
    let _: fn(&Dataset, &str, &QueryOptions) -> Result<QueryResult> = Dataset::query_with;
    let _: fn(&Dataset, &str) -> Result<Solutions> = Dataset::select;
    let _: fn(&Dataset, &str) -> Result<bool> = Dataset::ask;
    let _: fn(&Dataset, &str) -> Result<UpdateStats> = Dataset::update;
}

/// Library calls with no HTTP operation. Keep their binding decisions explicit too.
const EXTRA_KEYS: &[&str] = &[
    "algorithms.query_text",
    "algorithms.run_write",
    "algorithms.stats",
    "algorithms.stats_of",
    "catalog.open",
    "catalog.memory",
    "catalog.inspect",
    "catalog.get",
    "catalog.get_by_id",
    "catalog.attach",
    "catalog.reserve",
    "catalog.repositories",
    "dataset.open",
    "dataset.auto_compact",
    "dataset.memory",
    "dataset.dataset_id",
    "dataset.head_commit",
    "dataset.select",
    "dataset.select_cursor",
    "dataset.select_cursor_with",
    "dataset.ask",
    "dataset.construct",
    "dataset.transaction",
    "dataset.quads",
    "dataset.contains_all",
    "dataset.insert",
    "dataset.remove",
    "dataset.clone_to_with",
    "dataset.clone_to_memory_with",
    "dataset.branch",
    "dataset.run_mapping",
    "evidence.claim_states",
    "evidence.configure",
    "history.wait_for_commit",
    "history.prune",
    "history.tick",
    "indexes.vector.embed_until_idle",
    "repositories.open",
    "repositories.with_fixed",
];

#[allow(dead_code)]
fn check_library_only_calls(ds: &Dataset, cat: &sparkles::Catalog) {
    sparkles::Catalog::open("data", Default::default());
    sparkles::Catalog::memory(Default::default());
    sparkles::Catalog::inspect("data");
    cat.get("d");
    cat.get_by_id(ds.dataset_id());
    cat.attach("d", sparkles::catalog::Attach::Memory);
    cat.reserve("d", sparkles::catalog::ReservationKind::Clone, "holder");
    Dataset::open("db");
    ds.auto_compact(Default::default());
    Dataset::memory();
    ds.dataset_id();
    ds.head_commit();
    ds.select("SELECT * {}");
    ds.select_cursor("SELECT * {}");
    ds.select_cursor_with("SELECT * {}", &Default::default(), &Default::default());
    ds.ask("ASK {}");
    ds.construct("CONSTRUCT {} {}");
    ds.transaction(|_| Ok(()));
    ds.quads(None, None, None, None);
    ds.contains_all([any::<oxrdf::QuadRef<'_>>()]);
    ds.insert(any());
    ds.remove(any());
    ds.branch("dev");
    ds.run_mapping("", None, &any(), &any(), None);
    ds.clone_to_with("clone", &Default::default(), &Default::default());
    ds.clone_to_memory_with("clone", &Default::default(), &Default::default());
    let _ = sparkles::evidence::binding::claim_states(ds, None, None, "", &[], &any());
    let _ = sparkles::evidence::configure(ds, &any(), &any());
    ds.algorithms().query_text(&any(), false);
    ds.algorithms().stats(&any(), &Default::default());
    ds.algorithms()
        .stats_of(ds.snapshot(), &any(), &Default::default());
    ds.algorithms().run_write(
        &any(),
        &Default::default(),
        None,
        &sparkles::task::Control::none(),
    );
    ds.history().wait_for_commit(0, std::time::Duration::ZERO);
    ds.history().prune();
    ds.history().tick();
    ds.indexes()
        .vector()
        .embed_until_idle(std::time::Duration::ZERO);
    #[cfg(feature = "ontology")]
    {
        let scope = ds.ontology().graph("default");
        scope.open();
        scope.edit(|e| e.add(any()).map(|_| ()));
    }
    #[cfg(feature = "backup")]
    {
        let repos = cat.repositories().unwrap();
        repos.open("r");
        repos.with_fixed(&[]);
    }
}

#[test]
fn every_surface_key_has_a_binding_decision() {
    use std::collections::BTreeSet;
    let mut keys: BTreeSet<&str> = entries()
        .iter()
        .filter_map(|(_, entry)| {
            if let Entry::Op(key) = entry {
                Some(*key)
            } else {
                None
            }
        })
        .collect();
    keys.extend(EXTRA_KEYS.iter().copied());
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/bindings.toml");
    let bindings: toml::Table = std::fs::read_to_string(path)
        .expect("bindings.toml")
        .parse()
        .expect("valid bindings TOML");
    let mut problems = Vec::new();
    for key in &keys {
        match bindings.get(*key).and_then(toml::Value::as_table) {
            None => problems.push(format!("surface key `{key}` has no entry in `crates/sparkles/bindings.toml`. Add its python, jvm and node names, or planned or skip with a reason.")),
            Some(entry) => {
                for column in ["python", "jvm", "node"] {
                    let value = entry.get(column).and_then(toml::Value::as_str).unwrap_or("").trim();
                    if value.is_empty() || value == "planned:" || value == "skip:" {
                        problems.push(format!("surface key `{key}` needs a nonempty `{column}` binding decision"));
                    }
                }
                if entry.keys().any(|k| !["python", "jvm", "node"].contains(&k.as_str())) {
                    problems.push(format!("surface key `{key}` has an unknown binding column"));
                }
            }
        }
    }
    for key in bindings.keys() {
        if !keys.contains(key.as_str()) {
            problems.push(format!(
                "bindings.toml has stale surface key `{key}`; remove it or add its parity entry"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Resolve the mapped names on their declaring types. Keep this check usable in
/// shallow repository checkouts where the historical comparison cannot run.
#[test]
fn named_jvm_and_node_bindings_exist_in_source() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.join("../..");
    // cargo package supplies both of these files in the unpacked crate.
    if manifest.join(".cargo_vcs_info.json").is_file()
        && manifest.join("Cargo.toml.orig").is_file()
        && !root.join("Cargo.toml").exists()
    {
        return;
    }
    let result = std::process::Command::new("python3")
        .arg(root.join("scripts/binding_sources.py"))
        .output()
        .expect("binding source parity requires Python 3.11+");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
