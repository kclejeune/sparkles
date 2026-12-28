"""P06's native handles: ownership, administration, history and controlled work."""
from __future__ import annotations

import gc
import inspect
import threading
import time
from pathlib import Path

import pytest
import sparkles
from sparkles import Catalog, Dataset, CancelToken, CancelledError, CatalogLockedError, ConflictError, InvalidInputError, NotFoundError

DATA = '@prefix ex: <http://ex.org/> . ex:a a ex:Person; ex:name "Ann" .'


def test_catalog_ownership_lock_and_identity(tmp_path: Path) -> None:
    with Catalog(tmp_path / "catalog") as cat:
        ds = cat.create("wiki")
        ds.load(DATA, "turtle")
        identity = ds.dataset_id
        assert cat.get("wiki") is ds
        assert cat.get_by_id(identity) is ds
        assert cat.get("missing") is None and cat.info("missing") is None
        with pytest.raises(KeyError):
            cat["missing"]
        with pytest.raises(CatalogLockedError):
            Catalog(tmp_path / "catalog")
        assert Catalog.inspect(tmp_path / "catalog")[0].id == identity
        with pytest.raises(ConflictError):
            cat.rename("wiki", "renamed")
        handle = ds.snapshots
        ds.close()
        with pytest.raises(InvalidInputError, match="closed"):
            handle.list()
        renamed = cat.rename("wiki", "renamed")
        assert renamed.dataset_id == identity and len(renamed) == 2
        copied = cat.clone_dataset("renamed", "copy")
        assert copied.dataset_id != identity and len(copied) == 2
        ds = cat["renamed"]
        ds.branches.create("work")
        child = ds.branch("work")
        del handle, ds, renamed
        gc.collect()
        reservation = cat.reserve("pending")
    assert child.closed and copied.closed
    # The context also closes a reservation and branch after its original wrapper dies.
    with Catalog(tmp_path / "catalog") as cat:
        assert cat.info("pending") is None
        cat.delete("copy")
        assert cat.get("copy") is None


def test_delete_refuses_live_handles(tmp_path: Path) -> None:
    with Catalog(tmp_path / "catalog") as cat:
        ds = cat.create("wiki")
        ds.load(DATA, "turtle")
        # an old handle could otherwise write into a dataset created later as /wiki
        with pytest.raises(ConflictError, match="live handles"):
            cat.delete("wiki")
        assert len(cat["wiki"]) == 2
        ds.close()
        assert cat.delete("wiki")
        assert cat.get("wiki") is None
        assert len(cat.create("wiki")) == 0


@pytest.mark.skipif("backup" not in sparkles.FEATURES, reason="built without backup")
def test_in_place_restore_fails_fast_while_the_caller_holds_the_dataset(tmp_path: Path) -> None:
    repo = sparkles.BackupRepository.open((tmp_path / "repo").as_uri())
    with Catalog(tmp_path / "catalog") as cat:
        ds = cat.create("wiki")
        ds.load(DATA, "turtle")
        ds.backups(repo).create("one")
        ds.update("INSERT DATA { <urn:later> <urn:p> 1 }")
        started = time.monotonic()
        with pytest.raises(sparkles.BackupError) as error:
            cat.restore(repo, "one", name="wiki", in_place=True)
        assert error.value.code == "dataset-busy"
        assert time.monotonic() - started < 10
        assert len(ds) == 3
        ds.close()
        restored = cat.restore(repo, "one", name="wiki", in_place=True)
        assert len(restored) == 2


def test_native_properties_replace_and_settings(tmp_path: Path) -> None:
    with Dataset(tmp_path / "db") as ds:
        ds.load(DATA, "turtle")
        for old in ("create_snapshot", "delete_snapshot", "set_retention", "reason", "validate_shacl", "enable_text", "vector_index", "set_write_validation"):
            assert not hasattr(ds, old)
        assert ds.snapshots.get("missing") is None
        with pytest.raises(AttributeError):
            ds.snapshots = None
        ds.settings.quota.set(max_bytes=1 << 20)
        assert ds.settings.quota.get()["maxBytes"] == 1 << 20
        ds.settings.quota.reset()
        assert ds.settings.quota.get()["maxBytes"] is None
        ds.settings.describe.set("scbd")
        assert ds.settings.describe.get()["mode"] == "scbd"
        ds.settings.describe.reset()
        ds.set_prefix("ex", "http://ex.org/")
        assert ds.remove_prefix("ex")
        assert "ex" not in ds.prefixes
        assert ds.stats()["quads"] == 2
        assert isinstance(ds.explain("SELECT * WHERE {?s ?p ?o}")["plan"], str)
        ds.clear_cache()
        ds.replace('<http://ex.org/b> <http://ex.org/p> 1 .', format="turtle")
        assert len(ds) == 1


def test_diff_feed_schema_and_immutable_records() -> None:
    with Dataset() as ds:
        ds.settings.retention.set(keep_commits=10)
        ds.load(DATA, "turtle")
        first = ds.head_commit.seq
        snap = ds.snapshots.create("before")
        ds.load('@prefix ex: <http://ex.org/> . ex:b a ex:Book .', "turtle")
        diff = ds.history.diff(first)
        assert diff.added == 1 and diff.removed == 0
        assert len(diff) == 1 and list(diff)[0][0] == "+"
        with pytest.raises(AttributeError):
            diff.added = 99
        with pytest.raises(AttributeError):
            snap.name = "changed"
        page = ds.history.changes(first)
        assert page.next == ds.head_commit.seq
        assert len(page.commits) == 1 and list(page)[0].added == 1
        assert list(page.commits[0])[0][0] == "+"
        assert ds.history.commit(first).seq == first
        assert ds.history.commit(999) is None
        change = ds.schema.diff(first)
        assert [c["iri"] for c in change["classes"]["added"]] == ["http://ex.org/Book"]
        assert ds.schema.report()["dataset"] == "dataset"
        assert isinstance(ds.schema.void(), str)
        assert isinstance(ds.schema.draft_shapes(format="json"), dict)


def test_stored_query_parameters_and_versions() -> None:
    with Dataset() as ds:
        ds.load(DATA, "turtle")
        query = "SELECT ?name WHERE {?person <http://ex.org/name> ?name}"
        saved = ds.queries.put("by-person", query, parameters={"person": {"type": "iri", "required": True}})
        assert saved["created"]
        rows = list(ds.queries.run("by-person", {"person": "http://ex.org/a"}))
        assert rows[0]["name"].value == "Ann"
        with pytest.raises(InvalidInputError):
            ds.queries.run("by-person", {})
        with pytest.raises(ConflictError):
            ds.queries.put("by-person", query, if_version=99)
        assert ds.queries.get("by-person")["version"] == 1
        assert len(ds.queries.versions("by-person")) == 1
        assert ds.queries.delete("by-person")
        with pytest.raises(NotFoundError):
            ds.queries.run("by-person")


def test_stored_query_list_parameter() -> None:
    with Dataset() as ds:
        ds.load(DATA, "turtle")
        query = "SELECT ?name WHERE {?person <http://ex.org/name> ?name}"
        ds.queries.put("names", query, parameters={"person": {"type": "iri", "list": True}})
        rows = list(ds.queries.run("names", {"person": ["http://ex.org/a"]}))
        assert [r["name"].value for r in rows] == ["Ann"]
        # an empty list is an empty VALUES block: no rows, never every row
        assert list(ds.queries.run("names", {"person": []})) == []


def test_query_list_binding() -> None:
    with Dataset() as ds:
        ds.load(DATA, "turtle")
        query = "SELECT ?name WHERE {?person <http://ex.org/name> ?name}"
        rows = list(ds.query(query, bindings={"person": [sparkles.NamedNode("http://ex.org/a")]}))
        assert [r["name"].value for r in rows] == ["Ann"]


def test_graph_algorithms_and_named_projections() -> None:
    with Dataset() as ds:
        ds.load(
            "@prefix ex: <http://ex.org/> . ex:a ex:p ex:b . ex:b ex:p ex:c . ex:c ex:p ex:a . ex:d ex:p ex:e .",
            "turtle",
        )
        algo = ds.algorithms
        saved = algo.projections.put("p", {"predicates": ["http://ex.org/p"], "direction": "undirected"})
        assert saved["created"] and saved["stored"]["revision"] == 1
        assert algo.projections.get("p")["definition"]["predicates"][0]["iri"] == "http://ex.org/p"
        assert [p["name"] for p in algo.projections.list()] == ["p"]
        rows = list(algo.run({"algorithm": "wcc", "projection": "p"}))
        assert len(rows) == 5
        assert len({row["component"].value for row in rows}) == 2
        stats = algo.stats({"algorithm": "pageRank", "projection": "p"})
        assert stats["nodes"] == 5
        with pytest.raises(InvalidInputError):
            algo.run({"algorithm": "nope"})
        with pytest.raises(ConflictError):
            algo.projections.put("p", {"direction": "forward"}, if_revision=7)
        report = algo.run_write(
            {
                "algorithm": "pageRank",
                "projection": "p",
                "write": {"graph": "http://ex.org/out", "predicates": {"score": "http://ex.org/rank"}, "batchSize": 2},
            }
        )
        assert report["status"] == "complete" and report["triples"] == 5 and report["commits"] == 3
        count = list(ds.query("SELECT (COUNT(*) AS ?n) WHERE { GRAPH <http://ex.org/out> { ?s <http://ex.org/rank> ?r } }"))
        assert count[0]["n"].value == "5"
        assert algo.projections.delete("p")
        assert algo.projections.list() == []


def test_graphalytics_clustering_request() -> None:
    with Dataset() as ds:
        ds.load("@prefix ex: <http://ex.org/> . ex:a ex:p ex:b, ex:c . ex:b ex:p ex:c .", "turtle")
        req = {"algorithm": "clustering", "projection": {"predicates": ["http://ex.org/p"]}, "params": {"graphalytics": True}}
        rows = list(ds.algorithms.run(req))
        assert len(rows) == 3
        assert all(set(row.keys()) == {"node", "coefficient"} and float(row["coefficient"].value) == 0.5 for row in rows)
        assert ds.algorithms.stats(req)["nodes"] == 3


@pytest.mark.skipif("graphql" not in sparkles.FEATURES, reason="built without GraphQL")
def test_graphql_draft_install_execute() -> None:
    with Dataset() as ds:
        ds.load(DATA, "turtle")
        draft = ds.graphql.draft()
        ds.graphql.config.set({"sdl": draft["sdl"]})
        assert "type Person" in ds.graphql.sdl()
        assert ds.graphql.execute("{ allPerson { nodes { name } } }")["data"] == {"allPerson": {"nodes": [{"name": "Ann"}]}}
        assert len(ds.graphql.versions()) == 1
        ds.graphql.config.reset()
        assert ds.graphql.config.get() is None


@pytest.mark.skipif("backup" not in sparkles.FEATURES, reason="built without backup")
def test_backup_restore_progress_and_callback_failure(tmp_path: Path) -> None:
    repo = sparkles.BackupRepository.open((tmp_path / "repo").as_uri())
    with pytest.raises(InvalidInputError):
        repo.gc(grace=1e300)
    with Catalog(tmp_path / "catalog") as cat:
        ds = cat.create("wiki")
        ds.load(DATA, "turtle")
        seen = []
        backup = ds.backups(repo).create("one", progress=lambda f, m: seen.append(f))
        assert seen and seen == sorted(seen) and seen[-1] == 1.0
        assert backup.dataset_id == ds.dataset_id
        assert ds.backups(repo).list()[0].name == "one"
        copied = cat.restore(repo, "one", name="copy")
        assert copied.dataset_id != ds.dataset_id and len(copied) == len(ds)
        assert len(repo.backups()) == 1
        token = CancelToken()
        failure = RuntimeError("stop backup")
        def stop(f, m):
            raise failure
        with pytest.raises(RuntimeError) as caught:
            ds.backups(repo).create("cancelled", cancel=token, progress=stop)
        assert caught.value is failure and token.cancelled
        assert ds.backups(repo).get("cancelled") is None
        with pytest.raises(sparkles.BackupError) as error:
            ds.backups(repo).verify("missing")
        assert error.value.code


def test_wait_for_commit_releases_gil_and_cancels() -> None:
    with Dataset() as ds:
        def write():
            time.sleep(0.05)
            ds.load(DATA, "turtle")
        worker = threading.Thread(target=write)
        worker.start()
        assert ds.history.wait_for_commit(0, timeout=2) == 1
        worker.join()
        assert ds.history.wait_for_commit(1, timeout=0.01) is None
        token = CancelToken()
        token.cancel()
        with pytest.raises(CancelledError):
            ds.history.wait_for_commit(1, cancel=token)
        with pytest.raises(CancelledError):
            ds.schema.report(cancel=token)


def test_merge_operations_validate_options_in_order(tmp_path: Path) -> None:
    with Dataset(tmp_path / "db") as ds:
        ds.load(DATA, "turtle")
        ds.branches.create("work")
        commit = ds.head_commit.seq
        for name, args in [
            ("merge", ("work",)),
            ("revert", (commit,)),
            ("cherry_pick", ("work", commit)),
        ]:
            for prefix in ("", "preview_"):
                call = getattr(ds.branches, prefix + name)
                with pytest.raises(InvalidInputError, match="scope must be cell, subject or quad"):
                    call(*args, scope="bad", on_conflict="bad")
                with pytest.raises(InvalidInputError, match="on_conflict must be ours, theirs, base or union"):
                    call(*args, on_conflict="bad", resolutions=[{}])


def test_branches_preview_merge_and_close(tmp_path: Path) -> None:
    with Dataset(tmp_path / "db") as ds:
        ds.load(DATA, "turtle")
        ds.branches.create("work")
        branch = ds.branch("work")
        branch.load('<http://ex.org/b> <http://ex.org/name> "Bee" .', "turtle")
        preview = ds.branches.preview_merge("work")
        assert preview["changes"]["inserted"] == 1 and preview["commit"] is None
        merged = ds.branches.merge("work", message="reviewed")
        assert merged["merged"] and merged["commit"]["message"] == "reviewed"
        assert len(ds) == 3
        assert ds.branches.commit_graph()["commits"][0]["seq"] == ds.head_commit.seq
        with pytest.raises(ConflictError):
            ds.branches.create("work")
        with pytest.raises(NotFoundError):
            ds.branch("missing")
        ds.close()
        # A branch is a separate dataset view and remains usable until closed.
        assert len(branch) == 3
        branch.close()


def test_syntax_utilities() -> None:
    assert sparkles.check_iri("http://ex.org/a")["errors"] == []
    assert sparkles.check_langtag("en-us")["canonical"] == "en-US"
    assert sparkles.check_data("<a> <b> .", "turtle")["message"]
    assert "SELECT" in sparkles.parse_query("SELECT * WHERE {?s ?p ?o}")
    assert "INSERT" in sparkles.parse_update("INSERT DATA {<a:s> <a:p> 1}")


@pytest.mark.skipif("shacl" not in sparkles.FEATURES, reason="built without SHACL")
def test_validation_cancellation_and_callback_exception() -> None:
    ds = Dataset()
    ds.load(DATA, "turtle")
    token = CancelToken()
    token.cancel()
    with pytest.raises(CancelledError):
        ds.validation.shacl("", cancel=token)
    failure = ValueError("validator callback")
    def stop(f, m):
        raise failure
    with pytest.raises(ValueError) as error:
        ds.validation.shacl("", progress=stop)
    assert error.value is failure
    assert len(ds) == 2


def test_stored_query_progress_and_pre_cancel() -> None:
    ds = Dataset()
    ds.queries.put("all", "SELECT * WHERE {?s ?p ?o}")
    seen = []
    assert list(ds.queries.run("all", progress=lambda f, m: seen.append(f))) == []
    assert seen[0] == 0 and seen[-1] == 1
    token = CancelToken()
    token.cancel()
    with pytest.raises(CancelledError):
        ds.queries.run("all", cancel=token)


def test_branch_relink_preserves_state_identity_and_restarts(tmp_path: Path) -> None:
    path = tmp_path / "db"
    with Dataset(path) as ds:
        ds.load(DATA, "turtle")
        ds.branches.create("work")
        work = ds.branch("work")
        work.update('INSERT DATA { _:branch <urn:p> "branch" }')
        identity, head, size = work.dataset_id, work.head_commit.seq, len(work)
        ds.update('INSERT DATA { <urn:main> <urn:p> "main" }')
        ds.compact()
        token = CancelToken()
        token.cancel()
        with pytest.raises(CancelledError):
            ds.branches.relink("work", cancel=token)
        seen = []
        report = ds.branches.relink("work", progress=lambda f, m: seen.append(f))
        assert report["mode"] == "relink" and report["quads"] == size
        assert seen[0] == 0 and seen[-1] == 1
        assert work.dataset_id == identity and work.head_commit.seq == head
        assert len(work) == size
        assert not work.ask('ASK { <urn:main> <urn:p> "main" }')
        work.close()
    with Dataset(path) as ds:
        with ds.branch("work") as work:
            assert work.dataset_id == identity and work.head_commit.seq == head
            assert len(work) == size
            work.update('INSERT DATA { _:later <urn:p> "later" }')
            assert len(work) == size + 1


def test_branch_conflict_preview_contains_cells(tmp_path: Path) -> None:
    with Dataset(tmp_path / "db") as ds:
        ds.load('<urn:a> <urn:p> "base" .', "turtle")
        ds.branches.create("work")
        branch = ds.branch("work")
        ds.update('DELETE WHERE {<urn:a> <urn:p> ?o}; INSERT DATA {<urn:a> <urn:p> "ours"}')
        branch.update('DELETE WHERE {<urn:a> <urn:p> ?o}; INSERT DATA {<urn:a> <urn:p> "theirs"}')
        preview = ds.branches.preview_merge("work")
        assert preview["conflictCount"] == 1 and preview["cells"]
        with pytest.raises(ConflictError):
            ds.branches.merge("work")
        merged = ds.branches.merge("work", on_conflict="theirs")
        assert merged["conflicts"]["resolved"] == 1
        branch.close()


@pytest.mark.parametrize("kind", ["mem", "persistent"])
def test_branch_update_note_argument_presence(tmp_path: Path, kind: str) -> None:
    sig = inspect.signature(sparkles.Branches.update)
    assert list(sig.parameters) == ["self", "name", "protected", "note", "new_name"]
    note_param = sig.parameters["note"]
    assert note_param.kind is inspect.Parameter.KEYWORD_ONLY
    assert note_param.default is Ellipsis

    ds = Dataset() if kind == "mem" else Dataset(tmp_path / "db")
    with ds:
        created = ds.branches.create("work", note="initial")
        assert created["note"] == "initial"

        # Omitting note leaves the existing note unchanged across no-op and other updates.
        assert ds.branches.update("work")["note"] == "initial"
        protected = ds.branches.update("work", protected=True)
        assert protected["protected"] is True and protected["note"] == "initial"

        # Explicit string values replace the note, including the empty string.
        assert ds.branches.update("work", note="updated")["note"] == "updated"
        assert ds.branches.update("work", note="")["note"] == ""
        assert ds.branches.update("work", note="before clear")["note"] == "before clear"

        # Invalid note types raise TypeError without changing the stored note.
        for bad in (123, True, b"bytes", ["note"], Ellipsis, object()):
            with pytest.raises(TypeError):
                ds.branches.update("work", note=bad)  # type: ignore[arg-type]
        assert ds.branches.get("work")["note"] == "before clear"

        # Engine validation errors still apply to string notes and leave the note intact.
        with pytest.raises(InvalidInputError):
            ds.branches.update("work", note="x" * 1025)
        assert ds.branches.get("work")["note"] == "before clear"

        # Explicit note=None clears the note, and clearing again stays None.
        cleared = ds.branches.update("work", note=None)
        assert cleared["note"] is None and cleared["protected"] is True
        assert ds.branches.get("work")["note"] is None
        assert ds.branches.update("work", protected=False)["note"] is None
        assert ds.branches.update("work", note=None)["note"] is None

        # Combined update clears the note before renaming.
        ds.branches.update("work", note="renamed-soon")
        renamed = ds.branches.update("work", protected=True, note=None, new_name="moved")
        assert renamed["name"] == "moved"
        assert renamed["protected"] is True
        assert renamed["note"] is None

        # Main branch notes also distinguish omission from explicit clearing.
        assert ds.branches.update("main", note="main note")["note"] == "main note"
        assert ds.branches.update("main", protected=True)["note"] == "main note"
        assert ds.branches.update("main", note=None)["note"] is None
        assert ds.branches.get("main")["note"] is None

    with pytest.raises(InvalidInputError, match="closed"):
        ds.branches.update("moved", note=None)
