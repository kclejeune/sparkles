"""Offline unit tests for the massive-scale benchmark harnesses (scripts/bench-scale/)."""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import io
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCALE_DIR = ROOT / "scripts" / "bench-scale"
if str(SCALE_DIR) not in sys.path:
    sys.path.insert(0, str(SCALE_DIR))

import bench_scale  # noqa: E402
import bench_scale_common as common  # noqa: E402
import ldbc_snb  # noqa: E402
import osm_rdf  # noqa: E402
import scale_classic  # noqa: E402
import uniprot  # noqa: E402
import wdbench  # noqa: E402
import yago45  # noqa: E402


class BenchScaleTests(unittest.TestCase):
    def test_dry_run_all_six_harnesses(self):
        self.assertEqual(wdbench.main(["all", "--slice", "100m", "--engine", "sparkles,qlever", "--clean-after", "--dry-run"]), 0)
        self.assertEqual(ldbc_snb.main(["all", "--sf", "10", "--engine", "sparkles,qlever", "--clean-after", "--dry-run"]), 0)
        self.assertEqual(uniprot.main(["all", "--scale", "swissprot", "--engine", "sparkles,qlever", "--clean-after", "--dry-run"]), 0)
        self.assertEqual(osm_rdf.main(["all", "--region", "switzerland", "--engine", "sparkles,qlever", "--clean-after", "--dry-run"]), 0)
        self.assertEqual(yago45.main(["all", "--scale", "full", "--query-mode", "both", "--engine", "sparkles,qlever", "--clean-after", "--dry-run"]), 0)
        self.assertEqual(scale_classic.main(["all", "--suite", "all", "--scales", "10m,100m,1b", "--engine", "sparkles,qlever", "--clean-after", "--dry-run"]), 0)
        self.assertEqual(bench_scale.main(["sequential", "--profile", "tier1", "--dry-run"]), 0)

    def test_checksum_record_verify_and_clean_preserves_results(self):
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td)
            (wd / "download").mkdir()
            (wd / "data").mkdir()
            (wd / "sparkles.db").mkdir()
            (wd / "results").mkdir()
            sample = wd / "data" / "sample.nt"
            sample.write_text("<urn:s> <urn:p> <urn:o> .\n")
            rec = wd / "results" / "record.json"
            rec.write_text(json.dumps({"record": 3, "suite": "smoke", "scale": "1", "manifest": {}, "settings": {}, "results": []}))

            digest = common.sha256_file(sample)
            common.record_checksums(wd, {"data/sample.nt": digest})
            n, errs = common.verify_checksums(wd)
            self.assertEqual((n, errs), (1, []))

            archived = common.write_immutable_catalog_entry(wd / "results", rec)
            self.assertTrue(archived.exists())
            runs = json.loads((wd / "results" / "RUNS.json").read_text())
            self.assertEqual(runs["catalog_version"], 1)
            self.assertEqual(len(runs["sources"]), 1)

            common.clean_workdir(wd, scope="all", purge_results=False, dry_run=False)
            self.assertFalse((wd / "download").exists())
            self.assertFalse((wd / "data").exists())
            self.assertFalse((wd / "sparkles.db").exists())
            self.assertTrue(rec.exists())
            self.assertTrue(archived.exists())

    def test_wdbench_navigational_expansion(self):
        self.assertEqual(wdbench.expand_query_sets("navigational"), ["paths", "c2rpqs"])
        self.assertEqual(len(wdbench.expand_query_sets("all")), 5)

    def test_ldbc_graphdb_path_rewrite(self):
        sample = (
            "PREFIX path: <http://www.ontotext.com/path#>\n"
            "SELECT * WHERE {\n"
            "  SERVICE <http://www.ontotext.com/path#search> {\n"
            "    <urn:path> path:sourceNode ?src ;\n"
            "               path:destinationNode ?dst ;\n"
            "               path:distance ?dist .\n"
            "    SERVICE <urn:path> { ?start snvoc:directKnows ?fr. }\n"
            "  }\n"
            "}\n"
        )
        rewritten = ldbc_snb._rewrite_graphdb_extensions(sample, qname="interactive-complex-1")
        self.assertIsNotNone(rewritten)
        assert rewritten is not None
        self.assertNotIn("ontotext.com/path", rewritten)
        self.assertIn("MIN(?_ldbc_d) AS ?dist", rewritten)
        self.assertIn("GROUP BY ?src ?dst", rewritten)
        self.assertIn("snvoc:directKnows/snvoc:directKnows", rewritten)

        # Proprietary edge-binding / shortest-path queries must be skipped cleanly rather than altered silently.
        ic14 = (
            "PREFIX path: <http://www.ontotext.com/path#>\n"
            "SELECT * WHERE {\n"
            "  SERVICE <http://www.ontotext.com/path#search> {\n"
            "    <urn:path> path:pathIndex ?idx ; path:resultBinding ?edge .\n"
            "    SERVICE <urn:path> { ?a snvoc:directKnows ?b . }\n"
            "  }\n"
            "}\n"
        )
        self.assertIsNone(ldbc_snb._rewrite_graphdb_extensions(ic14, qname="interactive-complex-14"))
        self.assertIsNone(ldbc_snb._rewrite_graphdb_extensions(sample, qname="interactive-complex-13"))

    def test_ldbc_params_substitution_no_timestamp_fallback(self):
        rq = "VALUES (?p1 ?p2) { (sn:pers%person1Id% sn:pers%person2Id%) }"
        rendered = ldbc_snb.substitute_params(rq, {"person1Id": "42", "person2Id": "99"}, qname="ic13")
        self.assertEqual(rendered, "VALUES (?p1 ?p2) { (sn:pers42 sn:pers99) }")
        self.assertNotIn("2012-01-01", rendered)
        with self.assertRaises(ValueError):
            ldbc_snb.substitute_params("SELECT * WHERE { ?s ?p %unknownParam% }", {}, qname="bad")

    def test_osm_render_all_14_queries_and_uom_metre(self):
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td)
            queries = osm_rdf.materialize_queries(wd, "switzerland", dry_run=False)
            self.assertEqual(len(queries), 14)
            dist_calls = 0
            for qname, qpath in queries:
                text = qpath.read_text()
                self.assertIn("PREFIX uom: <http://www.opengis.net/def/uom/OGC/1.0/>", text)
                for ph in ("{bbox_wkt}", "{center_lon}", "{center_lat}", "{city_name}"):
                    self.assertNotIn(ph, text, f"unreplaced placeholder {ph} in {qname}")
                for m in re.finditer(r"geof:distance\(((?:[^()\"']|\"[^\"]*\"|\([^()]*\))+)\)", text):
                    dist_calls += 1
                    args = [a.strip() for a in m.group(1).split(",")]
                    self.assertEqual(len(args), 3, f"geof:distance in {qname} must take 3 args: {m.group(0)}")
                    self.assertEqual(args[2], "uom:metre")
            self.assertGreaterEqual(dist_calls, 4)

    def test_cleanup_refuses_symlink_escape_and_protects_results(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            outside = root / "outside"
            outside.mkdir()
            sentinel = outside / "keep.txt"
            sentinel.write_text("do not delete")

            wd = root / "staging"
            wd.mkdir()
            (wd / "results").mkdir()
            (wd / "results" / "record.json").write_text("{}")
            (wd / "data").symlink_to(outside)

            with self.assertRaises(SystemExit):
                common.clean_workdir(wd, scope="data", purge_results=False, dry_run=False)
            self.assertTrue(sentinel.exists())

            # Refusal on protected results/ path
            with self.assertRaises(SystemExit):
                common.safe_remove_path(wd, wd / "results" / "record.json", allow_results=False, dry_run=False)
            self.assertTrue((wd / "results" / "record.json").exists())

        # Refusal on symlinked intermediate component in scale_classic
            base = root / "classic"
            base.mkdir()
            (base / "watdiv").symlink_to(outside)
            with self.assertRaises(SystemExit):
                scale_classic.clean_classic_point(base / "watdiv" / "10m", "all", False, False, base_workdir=base)
            self.assertTrue(sentinel.exists())

            # P1-1: symlink at or above staging root must be caught BEFORE resolve()
            wd_link = root / "wd-link"
            wd_link.symlink_to(outside)
            with self.assertRaises(SystemExit):
                common.resolve_workdir("wdbench", "smoke", str(wd_link))
            with self.assertRaises(SystemExit):
                common.clean_workdir(wd_link, scope="all", purge_results=False, dry_run=False)
            with self.assertRaises(SystemExit):
                common.resolve_workdir("wdbench", "smoke", str(wd_link / "nested"))
            with self.assertRaises(SystemExit):
                common.clean_workdir(wd_link / "nested", scope="all", purge_results=False, dry_run=False)
            self.assertTrue(sentinel.exists())

    def test_scale_classic_sparkles_quoting_and_staging(self):
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td)
            point_dir = wd / "watdiv" / "10m"
            point_dir.mkdir(parents=True)
            parser = scale_classic.build_parser()

            # Reject shell metacharacters
            bad_args = parser.parse_args(["run", "--sparkles", "/tmp/sparkles;touch /tmp/pwned"])
            with self.assertRaises(SystemExit):
                scale_classic.build_runner_command("watdiv", "10m", point_dir, "sparkles", bad_args)

            # Stage executable with spaces in path into a shell-safe path
            spaced_dir = wd / "my binaries"
            spaced_dir.mkdir()
            fake_bin = spaced_dir / "sparkles"
            fake_bin.write_text("#!/bin/sh\nexit 0\n")
            fake_bin.chmod(0o755)
            ok_args = parser.parse_args(["run", "--sparkles", str(fake_bin)])
            _, env = scale_classic.build_runner_command("watdiv", "10m", point_dir, "sparkles", ok_args)
            self.assertNotIn(" ", env["SPARKLES"])
            self.assertTrue(Path(env["SPARKLES"]).is_file())

            # P1-2: reject metacharacters in point_dir and verify bench-watdiv.sh quotes binary paths
            bad_point = wd / "watdiv;touch" / "10m"
            with self.assertRaises(SystemExit):
                scale_classic.build_runner_command("watdiv", "10m", bad_point, "sparkles", ok_args)
            watdiv_sh = (ROOT / "scripts" / "bench-watdiv.sh").read_text()
            self.assertIn("sh_quote()", watdiv_sh)
            self.assertIn('$(sh_quote "$SPARKLES") load --create --loc sparkles.db data.nt', watdiv_sh)

    def test_engine_server_stop_never_kills_by_port(self):
        proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"], start_new_session=True)
        srv = common.EngineServer(engine="sparkles", port=29999, endpoint_url="", ready_url="", proc=proc)
        with mock.patch.object(common, "pid_on_port", side_effect=AssertionError("stop() must not inspect/kill by port")):
            srv.stop()
        self.assertIsNotNone(proc.poll())

    def test_engine_server_stop_escalates_process_group_after_leader_exits(self):
        # P1-3: leader spawns a SIGTERM-ignoring descendant and exits; stop() must still kill the process group.
        with tempfile.TemporaryDirectory() as td:
            pid_file = Path(td) / "child.pid"
            leader_code = (
                "import os, signal, subprocess, sys, time\n"
                "child = subprocess.Popen([sys.executable, '-c', "
                "'import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)'])\n"
                f"open({str(pid_file)!r}, 'w').write(str(child.pid))\n"
            )
            proc = subprocess.Popen([sys.executable, "-c", leader_code], start_new_session=True)
            proc.wait(timeout=10)
            self.assertIsNotNone(proc.poll())
            child_pid = int(pid_file.read_text().strip())
            # Child is still alive in the leader's process group
            os.kill(child_pid, 0)
            srv = common.EngineServer(engine="sparkles", port=29998, endpoint_url="", ready_url="", proc=proc)
            srv.stop(timeout_s=0.3)
            with self.assertRaises(ProcessLookupError):
                os.killpg(proc.pid, 0)
            with self.assertRaises(ProcessLookupError):
                os.kill(child_pid, 0)

    def test_wdbench_truncation_and_figshare_rejection(self):
        self.assertTrue(wdbench._upstream_exit_ok(0, allow_early_stop=False))
        self.assertFalse(wdbench._upstream_exit_ok(-signal.SIGPIPE, allow_early_stop=False))
        self.assertTrue(wdbench._upstream_exit_ok(-signal.SIGPIPE, allow_early_stop=True))
        self.assertTrue(wdbench._upstream_exit_ok(23, allow_early_stop=True))
        self.assertFalse(wdbench._upstream_exit_ok(23, allow_early_stop=False))

        with self.assertRaises(SystemExit) as cm:
            wdbench.main(["fetch", "--source", "figshare", "--slice", "smoke"])
        self.assertEqual(cm.exception.code, 2)
        with self.assertRaises(SystemExit) as cm:
            wdbench.main(["run", "--source", "figshare", "--slice", "smoke"])
        self.assertEqual(cm.exception.code, 2)

        # Truncated prefix slice must fail and leave no output file
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td)
            dest = wd / "data" / "wikidata-truthy-smoke.nt.zst"

            class FakeProc:
                def __init__(self, lines=None, rc=0):
                    self.stdout = iter(lines or [])
                    self.stdin = open(os.devnull, "wb")
                    self._rc = rc
                    self.terminated = False

                def poll(self):
                    return self._rc

                def terminate(self):
                    self.terminated = True

                def wait(self, timeout=None):
                    return self._rc

            class FakeStdout:
                def __init__(self, lines):
                    self._it = iter(lines)

                def __iter__(self):
                    return self._it

                def close(self):
                    pass

            curl_p = FakeProc(rc=0)
            curl_p.stdout = FakeStdout([])
            bzip_p = FakeProc(rc=0)
            bzip_p.stdout = FakeStdout([b"<urn:s1> <urn:p> <urn:o> .\n", b"<urn:s2> <urn:p> <urn:o> .\n"])
            zstd_p = FakeProc(rc=0)

            with mock.patch.object(wdbench.subprocess, "Popen", side_effect=[curl_p, bzip_p, zstd_p]):
                with self.assertRaises(SystemExit):
                    wdbench.stream_wikidata_slice(
                        "https://example.invalid/dump.nt.bz2",
                        dest,
                        target_triples=5,
                        sample_mode="prefix",
                        workdir=wd,
                        stream_http=True,
                        dry_run=False,
                    )
            zstd_p.stdin.close()
            self.assertFalse(dest.exists())

    def test_yago45_defaults_reifier_grouping_and_license(self):
        args = yago45.build_parser().parse_args([])
        self.assertEqual(args.query_mode, "base")

        # QLever-only rdf12 must be rejected cleanly
        with self.assertRaises(SystemExit) as cm:
            yago45.main(["run", "--scale", "tiny", "--query-mode", "rdf12", "--engine", "qlever", "--dry-run"])
        self.assertEqual(cm.exception.code, 2)

        lines = [
            "@prefix yago: <http://yago-knowledge.org/resource/> .",
            "@prefix schema: <http://schema.org/> .",
            "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .",
            '<< yago:Alice schema:memberOf yago:OrgA >> schema:startDate "2010-01-01T00:00:00Z"^^xsd:dateTime .',
            '<< yago:Alice schema:memberOf yago:OrgA >> schema:endDate "2015-01-01T00:00:00Z"^^xsd:dateTime .',
            '<< yago:Bob schema:memberOf yago:OrgA >> schema:startDate "2012-01-01T00:00:00Z"^^xsd:dateTime .',
        ]
        seen: set[str] = set()
        emitted = list(yago45.iter_ntx_reifications(lines, seen))
        nt_lines = [line for line, _ in emitted]
        # 2 distinct reified triples + 3 qualifier statements = 5 triples
        self.assertEqual(len(nt_lines), 5)
        self.assertEqual(len(seen), 2)
        start_line = [l for l in nt_lines if "startDate" in l and "2010-01-01" in l][0]
        end_line = [l for l in nt_lines if "endDate" in l and "2015-01-01" in l][0]
        self.assertEqual(start_line.split()[0], end_line.split()[0])
        self.assertIn("CC-BY-SA-3.0", Path(yago45.__file__).read_text())
        self.assertNotIn("CC-BY-SA-4.0", Path(yago45.__file__).read_text())

    def test_index_stamp_and_run_stage_isolation(self):
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td)
            f1 = wd / "data.nt"
            f1.write_text("<urn:s> <urn:p> <urn:o1> .\n")
            fake_loader = wd / "sparkles"
            fake_loader.write_text("#!/bin/sh\necho v1\n")
            spec_base = common.SuiteRunSpec(
                suite="yago45", scale="tiny", dataset_name="yago45",
                data_files=[f1], data_format="nt", data_license="CC-BY-SA-3.0",
                data_params="query_mode=base", queries=[],
            )
            spec_r12 = common.SuiteRunSpec(
                suite="yago45", scale="tiny", dataset_name="yago45",
                data_files=[f1], data_format="nt", data_license="CC-BY-SA-3.0",
                data_params="query_mode=rdf12", queries=[],
            )
            s1 = common.compute_index_stamp(spec_base, "sparkles", loader_bin=fake_loader)
            s2 = common.compute_index_stamp(spec_r12, "sparkles", loader_bin=fake_loader)
            self.assertNotEqual(s1, s2)
            # P1-8: changing loader binary must invalidate index stamp
            fake_loader.write_text("#!/bin/sh\necho v2-changed\n")
            s_bin = common.compute_index_stamp(spec_base, "sparkles", loader_bin=fake_loader)
            self.assertNotEqual(s1, s_bin)
            f1.write_text("<urn:s> <urn:p> <urn:o2> .\n")
            s3 = common.compute_index_stamp(spec_base, "sparkles", loader_bin=fake_loader)
            self.assertNotEqual(s_bin, s3)

            # P1-8: unique per-invocation staging dirs filter unselected engines and never share .current-run
            res = wd / "results"
            res.mkdir()
            (res / "load.json").write_text(json.dumps({"results": [{"command": "sparkles"}, {"command": "qlever"}]}))
            (res / "load-details.json").write_text(json.dumps({"sparkles": {"seconds": 1}, "qlever": {"seconds": 2}}))
            stage1 = common._prepare_run_stage(res, ["sparkles"])
            (stage1 / "q1.json").write_text("{}")
            stage2 = common._prepare_run_stage(res, ["sparkles"])
            self.assertNotEqual(stage1, stage2)
            self.assertTrue(stage1.name.startswith("run-"))
            self.assertTrue(stage2.name.startswith("run-"))
            self.assertFalse((stage2 / "q1.json").exists())
            load_filtered = json.loads((stage2 / "load.json").read_text())
            self.assertEqual([r["command"] for r in load_filtered["results"]], ["sparkles"])

    def test_verify_fails_on_missing_runs_json_and_fingerprint_mismatch(self):
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td)
            res = wd / "results"
            res.mkdir()
            rec_path = res / "record.json"
            rec_path.write_text(json.dumps({"record": 3, "suite": "smoke", "scale": "1", "manifest": {}, "settings": {}, "results": []}))

            # Missing RUNS.json must fail verify_workdir
            self.assertFalse(common.has_archived_record(res))
            with mock.patch.object(common.subprocess, "run", return_value=mock.Mock(returncode=0, stdout="", stderr="")):
                with self.assertRaises(SystemExit):
                    common.verify_workdir(wd, dry_run=False)

            # 2-engine mismatch where agrees=None and status='ok' must fail agreement check
            mismatch_rec = {
                "record": 3,
                "results": [
                    {"query": "q1", "mode": "warm", "engine": "sparkles", "status": "ok", "answer": {"rows": 10, "hash": "aaa", "agrees": None}},
                    {"query": "q1", "mode": "warm", "engine": "qlever", "status": "ok", "answer": {"rows": 10, "hash": "bbb", "agrees": None}},
                ],
            }
            errs = common._check_record_answer_agreement(mismatch_rec)
            self.assertEqual(len(errs), 1)
            self.assertIn("fingerprint mismatch", errs[0])

            # Matching 2-engine fingerprints pass
            match_rec = {
                "record": 3,
                "results": [
                    {"query": "q1", "mode": "warm", "engine": "sparkles", "status": "ok", "answer": {"rows": 10, "hash": "aaa", "agrees": True}},
                    {"query": "q1", "mode": "warm", "engine": "qlever", "status": "ok", "answer": {"rows": 10, "hash": "aaa", "agrees": True}},
                ],
            }
            self.assertEqual(common._check_record_answer_agreement(match_rec), [])

    def test_sequential_preserves_inherited_server_mem_max(self):
        # Default sequential run should not inject --server-mem-max unless explicitly passed
        captured: list[list[str]] = []

        def fake_main(argv):
            captured.append(list(argv))
            return 0

        with mock.patch.dict(bench_scale.SUITES, {k: mock.Mock(main=fake_main) for k in bench_scale.SUITES}):
            rc = bench_scale.main(["sequential", "--profile", "smoke", "--dry-run"])
        self.assertEqual(rc, 0)
        for argv in captured:
            self.assertNotIn("--server-mem-max", argv)

    def test_yago45_ntx_regex_and_prefix_expansion(self):
        prefixes = {
            "yago": "http://yago-knowledge.org/resource/",
            "schema": "http://schema.org/",
            "xsd": "http://www.w3.org/2001/XMLSchema#",
        }
        line = '<< yago:Belgium yago:populationNumber "+11584008"^^xsd:decimal >> schema:startDate "2022-01-01T00:00:00Z"^^xsd:dateTime'
        m = yago45.NTX_STAR_RE.match(line)
        self.assertIsNotNone(m)
        assert m is not None
        self.assertEqual(yago45._expand_prefixed(m.group(1), prefixes), "<http://yago-knowledge.org/resource/Belgium>")
        self.assertEqual(
            yago45._expand_literal_dt(m.group(3), prefixes),
            '"+11584008"^^<http://www.w3.org/2001/XMLSchema#decimal>',
        )

    def test_scale_classic_maps_10m_100m_1b(self):
        for suite in scale_classic.CLASSIC_SUITES:
            for sc in ("10m", "100m", "1b"):
                self.assertIn(sc, scale_classic.SCALE_MAP[suite])

    def _assert_balanced_sparql_braces(self, sparql: str) -> None:
        depth = 0
        for ch in sparql:
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                self.assertGreaterEqual(depth, 0, f"unmatched closing brace in:\n{sparql}")
        self.assertEqual(depth, 0, f"unbalanced braces (depth={depth}) in:\n{sparql}")

    def test_ldbc_upstream_ic1_ic5_ic10_ic11_rewrites(self):
        # Realistic upstream IC1: path:shortestPath + path:distanceBinding + path:maxPathLength 3 + nested SERVICE <urn:path>
        ic1 = (
            "PREFIX sn: <http://www.ldbc.eu/ldbc_socialnet/1.0/data/>\n"
            "PREFIX snvoc: <http://www.ldbc.eu/ldbc_socialnet/1.0/vocabulary/>\n"
            "PREFIX path: <http://www.ontotext.com/path#>\n"
            "SELECT ?friend ?dist WHERE {\n"
            "  SERVICE <http://www.ontotext.com/path#search> {\n"
            "    <urn:path> path:findPath path:shortestPath ;\n"
            "               path:sourceNode sn:pers%personId% ;\n"
            "               path:destinationNode ?friend ;\n"
            "               path:distanceBinding ?dist ;\n"
            "               path:maxPathLength 3 ;\n"
            "               path:startNode ?s ;\n"
            "               path:endNode ?e .\n"
            "    SERVICE <urn:path> {\n"
            "      ?s snvoc:knows ?knows .\n"
            "      ?knows snvoc:hasPerson ?e .\n"
            "    }\n"
            "  }\n"
            "  ?friend snvoc:firstName \"%firstName%\" .\n"
            "}\n"
        )
        rw1 = ldbc_snb._rewrite_graphdb_extensions(ic1, qname="interactive-complex-1")
        self.assertIsNotNone(rw1)
        assert rw1 is not None
        self.assertNotIn("ontotext.com/path", rw1)
        self.assertIn("MIN(?_ldbc_d) AS ?dist", rw1)
        self._assert_balanced_sparql_braces(rw1)
        sub1 = ldbc_snb.substitute_params(rw1, {}, qname="interactive-complex-1")
        self.assertEqual(re.findall(r"%[A-Za-z0-9_]+%", sub1), [])

        # Realistic upstream IC5: unused PREFIX path: + %personId% + %minDate%
        ic5 = (
            "PREFIX sn: <http://www.ldbc.eu/ldbc_socialnet/1.0/data/>\n"
            "PREFIX snvoc: <http://www.ldbc.eu/ldbc_socialnet/1.0/vocabulary/>\n"
            "PREFIX path: <http://www.ontotext.com/path#>\n"
            "SELECT ?forum WHERE {\n"
            "  sn:pers%personId% snvoc:directKnows ?friend .\n"
            "  ?forum snvoc:hasMember ?m .\n"
            "  ?m snvoc:hasPerson ?friend ; snvoc:joinDate ?jd .\n"
            "  FILTER(?jd > \"%minDate%\"^^<http://www.w3.org/2001/XMLSchema#dateTime>)\n"
            "}\n"
        )
        rw5 = ldbc_snb._rewrite_graphdb_extensions(ic5, qname="interactive-complex-5")
        self.assertIsNotNone(rw5)
        assert rw5 is not None
        self.assertNotIn("ontotext.com/path", rw5)
        self._assert_balanced_sparql_braces(rw5)
        sub5 = ldbc_snb.substitute_params(rw5, {}, qname="interactive-complex-5")
        self.assertEqual(re.findall(r"%[A-Za-z0-9_]+%", sub5), [])

        # Realistic upstream IC10: unused PREFIX path: + %personId% + %month%
        ic10 = (
            "PREFIX sn: <http://www.ldbc.eu/ldbc_socialnet/1.0/data/>\n"
            "PREFIX snvoc: <http://www.ldbc.eu/ldbc_socialnet/1.0/vocabulary/>\n"
            "PREFIX path: <http://www.ontotext.com/path#>\n"
            "SELECT ?friend WHERE {\n"
            "  sn:pers%personId% snvoc:directKnows/snvoc:directKnows ?friend .\n"
            "  ?friend snvoc:birthday ?bday .\n"
            "  FILTER(MONTH(?bday) = %month%)\n"
            "}\n"
        )
        rw10 = ldbc_snb._rewrite_graphdb_extensions(ic10, qname="interactive-complex-10")
        self.assertIsNotNone(rw10)
        assert rw10 is not None
        self.assertNotIn("ontotext.com/path", rw10)
        self._assert_balanced_sparql_braces(rw10)
        sub10 = ldbc_snb.substitute_params(rw10, {}, qname="interactive-complex-10")
        self.assertEqual(re.findall(r"%[A-Za-z0-9_]+%", sub10), [])
        self.assertIn("MONTH(?bday) = 5", sub10)

        # Realistic upstream IC11: bounded 2-hop SERVICE without distanceBinding + %countryName% + %workFromYear%
        ic11 = (
            "PREFIX sn: <http://www.ldbc.eu/ldbc_socialnet/1.0/data/>\n"
            "PREFIX snvoc: <http://www.ldbc.eu/ldbc_socialnet/1.0/vocabulary/>\n"
            "PREFIX path: <http://www.ontotext.com/path#>\n"
            "SELECT ?friend ?org WHERE {\n"
            "  SERVICE <http://www.ontotext.com/path#search> {\n"
            "    <urn:path> path:findPath path:allPaths ;\n"
            "               path:sourceNode sn:pers%personId% ;\n"
            "               path:destinationNode ?friend ;\n"
            "               path:maxPathLength 2 ;\n"
            "               path:startNode ?s ;\n"
            "               path:endNode ?e .\n"
            "    SERVICE <urn:path> {\n"
            "      { ?s snvoc:knows ?k . ?k snvoc:hasPerson ?e . }\n"
            "    }\n"
            "  }\n"
            "  ?friend snvoc:workAt ?w .\n"
            "  ?w snvoc:hasOrganisation ?org ; snvoc:workFrom ?wf .\n"
            "  ?org snvoc:isLocatedIn ?c . ?c <http://xmlns.com/foaf/0.1/name> \"%countryName%\" .\n"
            "  FILTER(?wf < %workFromYear%)\n"
            "}\n"
        )
        rw11 = ldbc_snb._rewrite_graphdb_extensions(ic11, qname="interactive-complex-11")
        self.assertIsNotNone(rw11)
        assert rw11 is not None
        self.assertNotIn("ontotext.com/path", rw11)
        self.assertIn("snvoc:directKnows/snvoc:directKnows", rw11)
        self.assertNotIn("snvoc:directKnows/snvoc:directKnows/snvoc:directKnows", rw11)
        self._assert_balanced_sparql_braces(rw11)
        sub11 = ldbc_snb.substitute_params(rw11, {}, qname="interactive-complex-11")
        self.assertEqual(re.findall(r"%[A-Za-z0-9_]+%", sub11), [])

    def test_wdbench_cache_validation_and_mode_key(self):
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td)
            dest = wd / "data" / "wikidata-truthy-smoke-prefix.nt.zst"
            dest.parent.mkdir(parents=True)
            dest.write_bytes(b"fake-zst-bytes")
            digest = common.sha256_file(dest)
            meta = wdbench._slice_meta_path(dest)

            # Missing metadata fails validation
            ok, _ = wdbench._validate_cached_slice(dest, target_triples=10, sample_mode="prefix")
            self.assertFalse(ok)

            # Valid metadata passes
            meta.write_text(json.dumps({"sample_mode": "prefix", "target_triples": 10, "triples": 10, "sha256": digest}))
            ok, _ = wdbench._validate_cached_slice(dest, target_triples=10, sample_mode="prefix")
            self.assertTrue(ok)

            # Wrong sample_mode fails
            ok, _ = wdbench._validate_cached_slice(dest, target_triples=10, sample_mode="subject-hash")
            self.assertFalse(ok)

            # Too few triples fails
            meta.write_text(json.dumps({"sample_mode": "prefix", "target_triples": 10, "triples": 5, "sha256": digest}))
            ok, _ = wdbench._validate_cached_slice(dest, target_triples=10, sample_mode="prefix")
            self.assertFalse(ok)

    def test_scale_classic_clean_after_requires_fresh_archived_record(self):
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            pdir = base / "sp2b" / "smoke"
            res = pdir / "results"
            res.mkdir(parents=True)
            data_nt = pdir / "data.nt"
            data_nt.write_text("<urn:s> <urn:p> <urn:o> .\n")
            # Pre-existing stale record from an earlier run that is already in RUNS.json
            stale = res / "record.json"
            stale.write_text(json.dumps({"record": 3, "suite": "sp2b", "scale": "smoke", "manifest": {}, "settings": {}, "results": []}))
            common.write_immutable_catalog_entry(res, stale)
            self.assertTrue(common.has_archived_record(res))
            self.assertFalse(common.has_archived_record(res, expected_sha256="0" * 64))

            # Runner exits 0 without writing a fresh record.json -> --clean-after must refuse and keep data.nt
            with mock.patch.object(scale_classic.subprocess, "run", return_value=mock.Mock(returncode=0)):
                with self.assertRaises(SystemExit):
                    scale_classic.main(
                        ["run", "--suite", "sp2b", "--scales", "smoke", "--workdir", str(base), "--clean-after"]
                    )
            self.assertTrue(data_nt.exists())
            self.assertFalse((res / "record.json").exists())
            self.assertTrue((res / "record.prev.json").exists())

    def test_ldbc_csv_gz_and_lowercase_headers(self):
        import gzip
        import io

        self.assertTrue(ldbc_snb._is_csv_member("Person/part-00000.csv"))
        self.assertTrue(ldbc_snb._is_csv_member("Person/part-00000.csv.gz"))
        self.assertFalse(ldbc_snb._is_csv_member("Person/part-00000.parquet"))
        self.assertEqual(ldbc_snb._table_name_for_member("dynamic/Person/part-00000.csv.gz"), "Person")
        self.assertEqual(ldbc_snb._table_name_for_member("Person.csv.gz"), "Person")
        self.assertEqual(
            ldbc_snb._normalize_csv_headers(["\ufeffid", "firstName", "LocationCityId", " Person1Id "]),
            ["id", "firstname", "locationcityid", "person1id"],
        )

        csv_body = "\ufeffid|firstname|lastname|locationcityid\n42|Ada|Lovelace|7\n".encode("utf-8")
        gz_buf = io.BytesIO()
        with gzip.GzipFile(fileobj=gz_buf, mode="wb") as gf:
            gf.write(csv_body)
        gz_buf.seek(0)
        rows = list(ldbc_snb._iter_ldbc_csv_rows(gz_buf, compressed=True))
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["id"], "42")
        self.assertEqual(rows[0]["firstname"], "Ada")
        self.assertEqual(rows[0]["locationcityid"], "7")

        plain_rows = list(ldbc_snb._iter_ldbc_csv_rows(io.BytesIO(csv_body), compressed=False))
        self.assertEqual(plain_rows, rows)

    def test_uniprot_sniff_rdf_syntax_and_union_default_graph_merge(self):
        import lzma

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            ttl_xz = root / "taxonomy-hierarchy.rdf.xz"
            with lzma.open(ttl_xz, "wb") as fh:
                fh.write(b"# UniProt hierarchy\nPREFIX : <http://purl.uniprot.org/core/>\n<urn:a> a :Taxon .\n")
            self.assertEqual(uniprot.sniff_rdf_syntax(ttl_xz), "ttl")

            at_prefix_xz = root / "keywords-hierarchy.rdf.xz"
            with lzma.open(at_prefix_xz, "wb") as fh:
                fh.write(b"@prefix up: <http://purl.uniprot.org/core/> .\n")
            self.assertEqual(uniprot.sniff_rdf_syntax(at_prefix_xz), "ttl")

            xml_xz = root / "taxonomy.rdf.xz"
            with lzma.open(xml_xz, "wb") as fh:
                fh.write(b'<?xml version="1.0" encoding="UTF-8"?>\n<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"/>\n')
            self.assertIsNone(uniprot.sniff_rdf_syntax(xml_xz))

        self.assertEqual(
            common._merge_sparkles_args(["--union-default-graph"], ""),
            "--union-default-graph",
        )
        self.assertEqual(
            common._merge_sparkles_args(["--union-default-graph"], "--union-default-graph --threads 4"),
            "--union-default-graph --threads 4",
        )

    def test_ensure_engine_server_alive_restarts_crashed_server(self):
        alive_proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"], start_new_session=True)
        alive_srv = common.EngineServer(engine="sparkles", port=29991, endpoint_url="", ready_url="", proc=alive_proc)
        try:
            self.assertTrue(alive_srv.is_alive())
            restarted = False

            def _should_not_restart():
                nonlocal restarted
                restarted = True
                return alive_srv

            got = common.ensure_engine_server_alive(alive_srv, check_ready=False, restart_fn=_should_not_restart)
            self.assertIs(got, alive_srv)
            self.assertFalse(restarted)
        finally:
            alive_srv.stop()

        dead_proc = subprocess.Popen([sys.executable, "-c", "raise SystemExit(137)"], start_new_session=True)
        dead_proc.wait(timeout=10)
        dead_srv = common.EngineServer(engine="sparkles", port=29992, endpoint_url="", ready_url="", proc=dead_proc)
        self.assertFalse(dead_srv.is_alive())
        replacement = common.EngineServer(engine="sparkles", port=29993, endpoint_url="http://127.0.0.1:29993", ready_url="", external=True)
        got2 = common.ensure_engine_server_alive(dead_srv, check_ready=False, restart_fn=lambda: replacement)
        self.assertIs(got2, replacement)

    def test_finalize_workdir_cleans_on_verify_failure(self):
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td)
            (wd / "download").mkdir()
            (wd / "data").mkdir()
            (wd / "sparkles.db").mkdir()
            res = wd / "results"
            res.mkdir()
            (wd / "data" / "big.nt").write_text("<urn:s> <urn:p> <urn:o> .\n")
            rec_path = res / "record.json"
            rec_path.write_text(json.dumps({
                "record": 3,
                "suite": "smoke",
                "scale": "1",
                "manifest": {},
                "settings": {},
                "results": [
                    {"query": "q1", "mode": "warm", "engine": "sparkles", "status": "ok", "answer": {"rows": 1, "hash": "aaa", "agrees": None}},
                    {"query": "q1", "mode": "warm", "engine": "qlever", "status": "ok", "answer": {"rows": 1, "hash": "bbb", "agrees": None}},
                ],
            }))
            archived = common.write_immutable_catalog_entry(res, rec_path)

            real_run = common.subprocess.run

            def _fake_run(cmd, *a, **kw):
                if isinstance(cmd, list) and any("bench-record.py" in str(c) for c in cmd):
                    return mock.Mock(returncode=0, stdout="", stderr="")
                return real_run(cmd, *a, **kw)

            with mock.patch.object(common.subprocess, "run", side_effect=_fake_run):
                with self.assertRaises(SystemExit) as cm:
                    common.finalize_workdir(wd, verify=True, clean_after=True, dry_run=False)
            self.assertEqual(cm.exception.code, 1)
            self.assertFalse((wd / "download").exists())
            self.assertFalse((wd / "data").exists())
            self.assertFalse((wd / "sparkles.db").exists())
            self.assertTrue(rec_path.exists())
            self.assertTrue(archived.exists())

    def test_is_ready_probes_sparql_endpoint_and_restarts_when_ping_ok_but_sparql_fails(self):
        import http.server
        import threading

        sparql_healthy = {"ok": False}

        class PartialFailureHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                if self.path == "/$/ping":
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(b"pong\n")
                else:
                    self.send_response(404)
                    self.end_headers()

            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(n).decode("utf-8", errors="replace")
                if self.path == "/ds/sparql" and "query=" in body and sparql_healthy["ok"]:
                    resp = b'{"head":{},"boolean":true}'
                    self.send_response(200)
                    self.send_header("Content-Type", "application/sparql-results+json")
                    self.send_header("Content-Length", str(len(resp)))
                    self.end_headers()
                    self.wfile.write(resp)
                else:
                    self.send_response(500)
                    self.end_headers()
                    self.wfile.write(b"sparql executor hung\n")

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), PartialFailureHandler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        port = server.server_address[1]

        proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"], start_new_session=True)
        srv = common.EngineServer(
            engine="jena",
            port=port,
            endpoint_url=f"http://127.0.0.1:{port}/ds/sparql",
            ready_url=f"http://127.0.0.1:{port}/$/ping",
            proc=proc,
        )
        try:
            # /$/ping returns 200, but /ds/sparql returns 500 -> is_ready() must be False and trigger restart.
            self.assertFalse(srv.is_ready(timeout_s=2.0))
            restarted = {"count": 0}
            replacement = common.EngineServer(
                engine="jena",
                port=port,
                endpoint_url=f"http://127.0.0.1:{port}/ds/sparql",
                ready_url=f"http://127.0.0.1:{port}/$/ping",
                external=True,
            )

            def _restart():
                restarted["count"] += 1
                return replacement

            got = common.ensure_engine_server_alive(srv, check_ready=True, restart_fn=_restart)
            self.assertIs(got, replacement)
            self.assertEqual(restarted["count"], 1)

            # Once SPARQL endpoint is healthy too, is_ready() returns True and does not restart.
            sparql_healthy["ok"] = True
            proc2 = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"], start_new_session=True)
            srv2 = common.EngineServer(
                engine="jena",
                port=port,
                endpoint_url=f"http://127.0.0.1:{port}/ds/sparql",
                ready_url=f"http://127.0.0.1:{port}/$/ping",
                proc=proc2,
            )
            try:
                self.assertTrue(srv2.is_ready(timeout_s=2.0))
                got2 = common.ensure_engine_server_alive(srv2, check_ready=True, restart_fn=_restart)
                self.assertIs(got2, srv2)
                self.assertEqual(restarted["count"], 1)
            finally:
                srv2.stop()
        finally:
            srv.stop()

    def test_hyperfine_ignore_failure_nonzero_exit_codes_triggers_readiness_restart(self):
        def _hf_payload(layout: str, exit_codes: list[int]) -> dict:
            if layout == "v1":
                return {
                    "results": [{
                        "command": "sparkles",
                        "mean": 0.01,
                        "stddev": 0.0,
                        "times": [0.01 + 0.01 * i for i in range(len(exit_codes))],
                        "exit_codes": exit_codes,
                    }]
                }
            return {
                "schema_version": 2,
                "metadata": {
                    "hyperfine_version": "2.0.0",
                    "start_time": "2026-11-01T20:12:25Z",
                    "platform": {"os": "Linux", "architecture": "x86_64"},
                },
                "primary_metric": "time_wall_clock",
                "results": [{
                    "command": "curl -sf http://127.0.0.1:28100/smoke/sparql",
                    "name": "sparkles",
                    "measurements": [
                        {
                            "time_wall_clock": {"value": 0.01 + 0.01 * i, "unit": "second"},
                            "exit_code": code,
                        }
                        for i, code in enumerate(exit_codes)
                    ],
                    "summary": {
                        "time_wall_clock": {
                            "unit": "second",
                            "count": len(exit_codes),
                            "mean": 0.015,
                            "stddev": 0.005,
                            "median": 0.015,
                            "min": 0.01,
                            "max": 0.02,
                        }
                    },
                }],
            }

        for layout in ("v1", "v2"):
            with self.subTest(layout=layout), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                ok_hf = root / "ok.hf.json"
                ok_hf.write_text(json.dumps(_hf_payload(layout, [0, 0])))
                self.assertFalse(common.hyperfine_json_has_failures(ok_hf))

                fail_hf = root / "fail.hf.json"
                fail_hf.write_text(json.dumps(_hf_payload(layout, [0, 28])))
                self.assertTrue(common.hyperfine_json_has_failures(fail_hf))

                empty_hf = root / "empty.hf.json"
                empty_hf.write_text(json.dumps({"results": []}))
                self.assertTrue(common.hyperfine_json_has_failures(empty_hf))

                # End-to-end check on run_suite's Hyperfine timing loop:
                # q1's probe succeeds, hyperfine (--ignore-failure) exits 0 with exit_codes=[0, 28],
                # so before q2, ensure_engine_server_alive must be called with check_ready=True.
                wd = root / "work"
                res_dir = wd / "results"
                logs_dir = wd / "logs"
                qdir = wd / "queries"
                for d in (res_dir, logs_dir, qdir):
                    d.mkdir(parents=True)
                q1 = qdir / "q1.rq"
                q2 = qdir / "q2.rq"
                q1.write_text("SELECT * WHERE { ?s ?p ?o } LIMIT 1\n")
                q2.write_text("SELECT * WHERE { ?s ?p ?o } LIMIT 1\n")
                data_nt = wd / "data.nt"
                data_nt.write_text("<urn:s> <urn:p> <urn:o> .\n")
                spec = common.SuiteRunSpec(
                    suite="smoke",
                    scale="tiny",
                    dataset_name="smoke",
                    data_files=[data_nt],
                    data_format="nt",
                    data_license="CC0",
                    data_params="tiny",
                    queries=[("q1", q1), ("q2", q2)],
                )
                parser = common.argparse.ArgumentParser()
                common.add_common_args(parser, "smoke", "tiny")
                args = parser.parse_args([
                    "run",
                    "--engine", "sparkles",
                    "--warmup", "0",
                    "--runs", "2",
                ])

                srv1 = mock.Mock(spec=common.EngineServer)
                srv1.engine = "sparkles"
                srv1.port = 28100
                srv1.endpoint_url = "http://127.0.0.1:28100/smoke/sparql"
                srv1.ready_url = "http://127.0.0.1:28100/api/v1/server/ready"
                srv1.external = False
                srv1.rss_mib.return_value = 64

                srv2 = mock.Mock(spec=common.EngineServer)
                srv2.engine = "sparkles"
                srv2.port = 28101
                srv2.endpoint_url = "http://127.0.0.1:28101/smoke/sparql"
                srv2.ready_url = "http://127.0.0.1:28101/api/v1/server/ready"
                srv2.external = False
                srv2.rss_mib.return_value = 64

                started = [srv1, srv2]
                start_calls = {"n": 0}
                check_ready_calls: list[bool] = []

                def fake_start(*a, **kw):
                    idx = start_calls["n"]
                    start_calls["n"] += 1
                    return started[min(idx, len(started) - 1)]

                def fake_ensure(srv, *, check_ready=False, restart_fn):
                    check_ready_calls.append(check_ready)
                    if check_ready:
                        return restart_fn()
                    return srv

                def fake_run(cmd, *a, **kw):
                    cmd_list = [str(c) for c in cmd]
                    if cmd_list and cmd_list[0] == "du":
                        return mock.Mock(returncode=0, stdout="0\t/tmp\n", stderr="")
                    if any("bench-answers.py" in c for c in cmd_list):
                        return mock.Mock(returncode=0, stdout="1\n", stderr="")
                    if cmd_list and (cmd_list[0] == "hyperfine" or cmd_list[0].endswith("/hyperfine")):
                        out_idx = cmd_list.index("--export-json") + 1
                        out_path = Path(cmd_list[out_idx])
                        # q1 fails one timed run under --ignore-failure (exit code 0 overall); q2 succeeds cleanly
                        codes = [0, 28] if "q1." in out_path.name else [0, 0]
                        out_path.write_text(json.dumps(_hf_payload(layout, codes)))
                        return mock.Mock(returncode=0, stdout="", stderr="")
                    if any("bench-record.py" in c for c in cmd_list) and "build" in cmd_list:
                        out_idx = cmd_list.index("--out") + 1
                        Path(cmd_list[out_idx]).write_text(json.dumps({
                            "record": 3, "suite": "smoke", "scale": "tiny", "manifest": {}, "settings": {}, "results": []
                        }))
                        return mock.Mock(returncode=0, stdout="", stderr="")
                    return mock.Mock(returncode=0, stdout="", stderr="")

                with (
                    mock.patch.object(common.shutil, "which", return_value="hyperfine"),
                    mock.patch.object(common, "resolve_engine_tools", return_value={"sparkles": {"bin": "/bin/true"}}),
                    mock.patch.object(common, "load_engines"),
                    mock.patch.object(common, "start_engine_server", side_effect=fake_start),
                    mock.patch.object(common, "ensure_engine_server_alive", side_effect=fake_ensure),
                    mock.patch.object(common.subprocess, "run", side_effect=fake_run),
                    mock.patch.object(common.time, "sleep"),
                ):
                    common.run_benchmark_suite(spec, args, wd)

                # Call sequence: answer(q1)=False, answer(q2)=False, timing(q1)=False, timing(q2)=True (after q1's non-zero exit_codes!)
                self.assertEqual(check_ready_calls, [False, False, False, True])
                self.assertEqual(start_calls["n"], 2)

    def test_ldbc_mixed_csv_and_csv_gz_streaming_tar_archive(self):
        import gzip
        import io
        import shutil
        import tarfile

        plain_csv = "\ufeffid|firstName|lastName|locationCityId\n1|Alice|Smith|10\n".encode("utf-8")
        gz_csv = gzip.compress("id|firstName|lastName|locationCityId\n2|Bob|Jones|20\n".encode("utf-8"))

        tar_buf = io.BytesIO()
        with tarfile.open(fileobj=tar_buf, mode="w") as tf:
            for name, payload in (("dynamic/Person/part-00000.csv", plain_csv), ("dynamic/Person/part-00001.csv.gz", gz_csv)):
                ti = tarfile.TarInfo(name=name)
                ti.size = len(payload)
                tf.addfile(ti, io.BytesIO(payload))
        tar_bytes = tar_buf.getvalue()

        # Streaming tar mode r|* wraps members in tarfile.ExFileObject backed by tarfile._Stream,
        # which has no .seekable() in Python 3.14. Both plain .csv and .csv.gz must stream cleanly.
        collected = []
        with tarfile.open(fileobj=io.BytesIO(tar_bytes), mode="r|*") as tf:
            for member in tf:
                fobj = tf.extractfile(member)
                self.assertIsNotNone(fobj)
                rows = list(ldbc_snb._iter_ldbc_csv_rows(fobj, compressed=member.name.endswith(".csv.gz")))
                collected.extend((member.name, r["id"], r["firstname"]) for r in rows)
        self.assertEqual(
            collected,
            [
                ("dynamic/Person/part-00000.csv", "1", "Alice"),
                ("dynamic/Person/part-00001.csv.gz", "2", "Bob"),
            ],
        )

        # If zstd is available, also test convert_ldbc_tar_zst_to_nt end-to-end on the mixed archive.
        zstd = shutil.which("zstd")
        if zstd:
            with tempfile.TemporaryDirectory() as td:
                root = Path(td)
                tar_zst = root / "ldbc.tar.zst"
                out_nt_zst = root / "ldbc.nt.zst"
                params_out = root / "params.json"
                subprocess.run([zstd, "-q", "-o", str(tar_zst)], input=tar_bytes, check=True)
                ldbc_snb.convert_ldbc_tar_zst_to_nt(tar_zst, out_nt_zst, params_out, max_rows=0, dry_run=False)
                nt_text = subprocess.run([zstd, "-dc", str(out_nt_zst)], capture_output=True, text=True, check=True).stdout
                self.assertIn("pers1", nt_text)
                self.assertIn("Alice", nt_text)
                self.assertIn("pers2", nt_text)
                self.assertIn("Bob", nt_text)


@unittest.skipUnless(shutil.which("zstd"), "needs zstd")
class LdbcRowCap(unittest.TestCase):
    """--max-rows-per-table caps a table over all of its part files, and a converted file
    serves only runs with the cap that made it."""

    PARTS = (
        ("dynamic/Person/part-0.csv", "id|firstName\n1|Alice\n2|Bob\n"),
        ("dynamic/Person_knows_Person/part-0.csv", "person1Id|person2Id\n2|3\n"),
        ("dynamic/Person/part-1.csv", "id|firstName\n3|Carol\n4|Dan\n"),
        ("static/Tag/part-0.csv", "id|name\n7|First\n"),
        ("static/Tag/part-1.csv", "id|name\n8|Second\n"),
    )

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.out = self.root / "data" / "ldbc.nt.zst"
        self.params = self.root / "data" / "params.json"
        self.archive(self.PARTS)

    def archive(self, parts):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w") as tf:
            for name, text in parts:
                ti = tarfile.TarInfo(name)
                ti.size = len(text.encode())
                tf.addfile(ti, io.BytesIO(text.encode()))
        subprocess.run(["zstd", "-qf", "-o", str(self.root / "a.tar.zst")], input=buf.getvalue(), check=True)

    def convert(self, cap):
        ldbc_snb.convert_ldbc_tar_zst_to_nt(self.root / "a.tar.zst", self.out, self.params, cap, dry_run=False)
        text = subprocess.run(["zstd", "-dc", str(self.out)], capture_output=True, text=True, check=True).stdout
        return re.findall(r"pers(\d+)> <\S+type>", text), json.loads(self.params.read_text())

    def test_the_cap_counts_a_table_over_its_part_files(self):
        self.assertEqual(self.convert(1)[0], ["1"])
        self.assertEqual(self.convert(3)[0], ["1", "2", "3"])
        self.assertEqual(self.convert(0)[0], ["1", "2", "3", "4"])

    def test_samples_come_from_the_first_rows_of_a_table(self):
        _, params = self.convert(0)
        self.assertEqual((params["personId"], params["firstName"], params["tag"]), ("1", "Alice", "First"))
        self.assertEqual((params["person1Id"], params["person2Id"]), ("2", "3"))

    def test_a_person_table_after_the_knows_table_keeps_the_pair(self):
        self.archive((self.PARTS[1], self.PARTS[0]))
        _, params = self.convert(0)
        self.assertEqual((params["personId"], params["person1Id"], params["person2Id"]), ("1", "2", "3"))

    def test_only_the_same_cap_reuses_the_file(self):
        self.convert(1)
        before = self.out.stat().st_mtime_ns
        self.convert(1)
        self.assertEqual(self.out.stat().st_mtime_ns, before)
        self.assertEqual(len(self.convert(0)[0]), 4)
        ldbc_snb.conversion_manifest(self.out).unlink()
        self.assertIn("is missing", ldbc_snb.conversion_difference(self.out, self.params, 0))
        before = self.out.stat().st_mtime_ns
        self.convert(0)
        self.assertNotEqual(self.out.stat().st_mtime_ns, before)
        self.assertIsNone(ldbc_snb.conversion_difference(self.out, self.params, 0))

    def test_a_truncated_archive_replaces_nothing(self):
        self.convert(1)
        kept = {p.name: p.read_bytes() for p in self.out.parent.iterdir()}
        # The tar stream ends at a member boundary, which tarfile takes for the end of the
        # archive, and only the decoder's exit status shows that data is missing.
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w") as tf:
            text = self.PARTS[0][1].encode()
            ti = tarfile.TarInfo(self.PARTS[0][0])
            ti.size = len(text)
            tf.addfile(ti, io.BytesIO(text))
        (self.root / "whole.tar").write_bytes(buf.getvalue()[:1024])
        real = shutil.which("zstd")
        fake = self.root / "zstd"
        fake.write_text(f'#!/bin/sh\n[ "$1" != -dc ] || {{ cat {self.root}/whole.tar; exit 1; }}\nexec {real} "$@"\n')
        fake.chmod(0o755)
        with mock.patch.object(ldbc_snb.shutil, "which", lambda _: str(fake)), self.assertRaises(SystemExit):
            ldbc_snb.convert_ldbc_tar_zst_to_nt(self.root / "a.tar.zst", self.out, self.params, 0, dry_run=False)
        self.assertEqual({p.name: p.read_bytes() for p in self.out.parent.iterdir()}, kept)

    def test_trailing_data_corruption_is_found(self):
        # Damage after the end-of-archive marker lies past what tarfile reads.
        whole = (self.root / "a.tar.zst").read_bytes()
        (self.root / "a.tar.zst").write_bytes(whole + b"not a zstd frame")
        with self.assertRaises(SystemExit):
            self.convert(0)
        self.assertEqual(list(self.out.parent.iterdir()), [])

    def test_a_failed_encoder_publishes_nothing(self):
        real = shutil.which("zstd")
        fake = self.root / "zstd"
        fake.write_text(f'#!/bin/sh\n[ "$1" = -dc ] || {{ cat > /dev/null; exit 1; }}\nexec {real} "$@"\n')
        fake.chmod(0o755)
        with mock.patch.object(ldbc_snb.shutil, "which", lambda _: str(fake)), self.assertRaises(SystemExit):
            ldbc_snb.convert_ldbc_tar_zst_to_nt(self.root / "a.tar.zst", self.out, self.params, 0, dry_run=False)
        self.assertEqual(list(self.out.parent.iterdir()), [])

    def test_a_locked_work_directory_is_refused(self):
        with (
            mock.patch.object(ldbc_snb, "run_action", return_value=0) as action,
            ldbc_snb.data_params.locked(self.root),
        ):
            for name in ("fetch", "run", "all", "clean", "verify"):
                with self.assertRaises(SystemExit):
                    ldbc_snb.main([name, "--sf", "1", "--workdir", str(self.root)])
            action.assert_not_called()
        busy = []

        def act(*_):
            with self.assertRaises(ldbc_snb.data_params.Busy), ldbc_snb.data_params.locked(self.root):
                pass
            busy.append(True)
            return 0

        with mock.patch.object(ldbc_snb, "run_action", act):
            self.assertEqual(ldbc_snb.main(["all", "--sf", "1", "--workdir", str(self.root)]), 0)
        self.assertEqual(busy, [True])

    def test_clean_of_an_absent_directory_touches_nothing(self):
        absent = self.root / "absent"
        with mock.patch.object(ldbc_snb, "run_action") as action, mock.patch.object(common, "clean_workdir") as clean:
            self.assertEqual(ldbc_snb.main(["clean", "--sf", "1", "--workdir", str(absent)]), 0)
        action.assert_not_called()
        clean.assert_not_called()
        self.assertFalse(absent.exists())

    def test_run_refuses_another_cap_and_records_its_own(self):
        self.out = self.root / "data" / "ldbc-sf1.nt.zst"
        self.params = self.root / "data" / "ldbc-sf1.sample-params.json"
        self.convert(5)
        specs = []
        run = ["run", "--sf", "1", "--workload", "bi", "--workdir", str(self.root)]
        with (
            mock.patch.object(common, "run_benchmark_suite", lambda spec, *_: specs.append(spec)),
            mock.patch.object(common, "finalize_workdir"),
        ):
            with self.assertRaises(SystemExit):
                ldbc_snb.main(run)
            self.assertEqual(specs, [])
            ldbc_snb.main([*run, "--max-rows-per-table", "5"])
            self.convert(0)
            ldbc_snb.main(run)
        self.assertEqual([s.data_params for s in specs], ["sf=1 workload=bi max_rows_per_table=5", "sf=1 workload=bi"])


if __name__ == "__main__":
    unittest.main()
