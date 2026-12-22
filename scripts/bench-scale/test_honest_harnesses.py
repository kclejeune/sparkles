#!/usr/bin/env python3
"""Stdlib unit tests for honest-comparison harnesses and opt-in GraphDB support."""

from __future__ import annotations

import argparse
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import scale_common as sc  # noqa: E402
import scale_concurrency  # noqa: E402
import scale_multitenant  # noqa: E402
import scale_rdfstar  # noqa: E402
import scale_recovery_rto  # noqa: E402
import scale_shacl_shex  # noqa: E402
import scale_streaming  # noqa: E402
import scale_timetravel_acl  # noqa: E402
import scale_update_federation  # noqa: E402
import scale_wdbench  # noqa: E402
import scale_write_churn  # noqa: E402

HONEST_MODULES = (
    scale_wdbench,
    scale_write_churn,
    scale_timetravel_acl,
    scale_multitenant,
    scale_streaming,
    scale_shacl_shex,
    scale_recovery_rto,
    scale_rdfstar,
    scale_update_federation,
)


class GraphDbSupportTests(unittest.TestCase):
    def test_graphdb_never_enabled_by_default(self) -> None:
        for mod in (*HONEST_MODULES, scale_concurrency):
            self.assertNotIn("graphdb", mod.DEFAULT_COMPARATORS, msg=mod.__name__)

    def test_free_edition_pins_sparkles_core_zero(self) -> None:
        args = argparse.Namespace(graphdb_edition="free")
        self.assertEqual(sc.graphdb_sparkles_core_pin(["sparkles", "graphdb"], args), "0")
        self.assertIsNone(sc.graphdb_sparkles_core_pin(["sparkles"], args))

    def test_paid_editions_do_not_pin_sparkles(self) -> None:
        for ed in ("standard", "enterprise"):
            args = argparse.Namespace(graphdb_edition=ed)
            self.assertIsNone(sc.graphdb_sparkles_core_pin(["sparkles", "graphdb"], args))

    def test_concurrency_skip_reason_by_edition(self) -> None:
        self.assertEqual(
            sc.graphdb_concurrency_skip_reason(argparse.Namespace(graphdb_edition="free")),
            "free_edition_2_query_cap",
        )
        for ed in ("standard", "enterprise"):
            self.assertIsNone(
                sc.graphdb_concurrency_skip_reason(argparse.Namespace(graphdb_edition=ed))
            )

    def test_apply_core_pin(self) -> None:
        cmd = ["sparkles", "serve"]
        self.assertEqual(sc.apply_core_pin(cmd, None), cmd)
        with mock.patch("shutil.which", return_value="/usr/bin/taskset"):
            self.assertEqual(sc.apply_core_pin(cmd, "0"), ["/usr/bin/taskset", "-c", "0", "sparkles", "serve"])
        with mock.patch("shutil.which", return_value=None):
            with self.assertRaises(RuntimeError):
                sc.apply_core_pin(cmd, "0")

    def test_concurrency_dry_run_graphdb_free_skips_and_pins(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            rc = scale_concurrency.main([
                "--scale", "smoke",
                "--comparators", "sparkles,graphdb",
                "--graphdb-edition", "free",
                "--dry-run",
                "--out", td,
            ])
            self.assertEqual(rc, 0)
            import json
            rec = json.loads((Path(td) / "record.json").read_text(encoding="utf-8"))
            self.assertEqual(rec["comparators"]["graphdb"]["status"], sc.STATUS_SKIPPED)
            self.assertEqual(rec["comparators"]["graphdb"]["note"], "free_edition_2_query_cap")
            self.assertEqual(rec["comparators"]["sparkles"]["core_pin"], "0")
            self.assertEqual(rec["core_pin"], "0")
            self.assertTrue(rec["graphdb"]["private_local_eval_only"])

    def test_concurrency_dry_run_graphdb_enterprise_no_pin(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            rc = scale_concurrency.main([
                "--scale", "smoke",
                "--comparators", "sparkles,graphdb",
                "--graphdb-edition", "enterprise",
                "--dry-run",
                "--out", td,
            ])
            self.assertEqual(rc, 0)
            import json
            rec = json.loads((Path(td) / "record.json").read_text(encoding="utf-8"))
            self.assertNotEqual(rec["comparators"]["graphdb"]["status"], sc.STATUS_SKIPPED)
            self.assertNotIn("core_pin", rec["comparators"]["sparkles"])


class SafetyAndFailurePropagationTests(unittest.TestCase):
    def test_fail_closed_memory_cap(self) -> None:
        args = argparse.Namespace(no_systemd=False, memory_cap_gb=28, allow_uncapped=False)
        with mock.patch.object(sc, "check_systemd_scope_available", return_value=False):
            with self.assertRaises(SystemExit):
                sc.enforce_memory_cap_policy(args)

    def test_exit_code_for_status(self) -> None:
        self.assertEqual(sc.exit_code_for_status(sc.STATUS_OK), 0)
        self.assertEqual(sc.exit_code_for_status(sc.STATUS_DRY_RUN), 0)
        for bad in (sc.STATUS_ERROR, sc.STATUS_OOM, sc.STATUS_TIMEOUT, "partial", "verification_failed"):
            self.assertNotEqual(sc.exit_code_for_status(bad), 0, msg=bad)

    def test_streaming_json_binding_counter_chunked(self) -> None:
        payload = (
            b'{"head":{"vars":["s","l"]},"results":{"bindings":['
            b'{"s":{"type":"uri","value":"http://ex/{1}"},"l":{"type":"literal","value":"a\\"}{b"}},'
            b'{"s":{"type":"uri","value":"http://ex/2"}},'
            b'{"s":{"type":"uri","value":"http://ex/3"}}'
            b']}}'
        )
        for step in (1, 3, 7, 19, len(payload)):
            st = {"in_str": False, "esc": False, "in_arr": False, "depth": 0, "tail": b"", "rows": 0}
            for off in range(0, len(payload), step):
                scale_streaming._count_json_bindings_chunk(payload[off : off + step], st)
            self.assertEqual(st["rows"], 3, msg=f"step={step}")

    def test_generators_deterministic_and_nonempty(self) -> None:
        wb_cfg = {"entities": 10, "cliques": 1, "hubs": 2, "tax_depth": 3, "warm_runs": 1}
        self.assertEqual(
            list(scale_wdbench.stream_ntriples(wb_cfg, 42)),
            list(scale_wdbench.stream_ntriples(wb_cfg, 42)),
        )
        self.assertGreater(len(list(scale_multitenant.stream_named_graphs_nq(5, 2))), 0)
        self.assertTrue(any("rdf:reifies <<(" in s for s in scale_rdfstar.stream_rdf12_ttl(3, 7)))
        gen, bad = scale_shacl_shex.stream_data_nt(40, 20)
        self.assertGreater(len(list(gen)), 0)
        self.assertEqual(bad, 2)


class R2ReviewFixTests(unittest.TestCase):
    def test_comparators_all_excludes_graphdb(self) -> None:
        for mod in (*HONEST_MODULES, scale_concurrency):
            parsed = sc.parse_comparators("all", mod.ALLOWED_COMPARATORS)
            self.assertNotIn("graphdb", parsed, msg=mod.__name__)
        # Explicit opt-in still includes graphdb when allowed
        explicit = sc.parse_comparators("sparkles,graphdb", scale_wdbench.ALLOWED_COMPARATORS)
        self.assertEqual(explicit, ["sparkles", "graphdb"])

    def test_graphdb_clear_repo_requires_allow_wipe_and_checks_status(self) -> None:
        with self.assertRaises(RuntimeError):
            sc.graphdb_clear_repo("http://127.0.0.1:1/repositories/x/statements", allow_wipe=False)

        fake_resp = mock.MagicMock(status=403)
        fake_resp.read.return_value = b"forbidden"
        fake_conn = mock.MagicMock()
        fake_conn.getresponse.return_value = fake_resp
        with mock.patch("http.client.HTTPConnection", return_value=fake_conn):
            with self.assertRaises(RuntimeError):
                sc.graphdb_clear_repo("http://127.0.0.1:1/repositories/x/statements", allow_wipe=True)

    def test_allocate_store_dir_is_exclusive(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            d1 = sc.allocate_store_dir(root, "rto-restore")
            d2 = sc.allocate_store_dir(root, "rto-restore")
            self.assertNotEqual(d1, d2)
            self.assertTrue(d1.is_dir() and d2.is_dir())

    def test_run_all_scale_boolean_flag_parsing(self) -> None:
        import subprocess
        with tempfile.TemporaryDirectory() as td:
            res = subprocess.run(
                [
                    "bash",
                    str(HERE / "run-all-scale.sh"),
                    "--suite", "wdbench",
                    "--scale", "smoke",
                    "--no-systemd",
                    "--allow-uncapped",
                    "--keep-data",
                    "--dry-run",
                    "--out", td,
                ],
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(res.returncode, 0, msg=res.stderr)
            self.assertTrue((Path(td) / "wdbench" / "record.json").is_file())

    def test_streaming_ttfb_reads_first_byte_before_chunks(self) -> None:
        import io
        read_sizes: list[int] = []
        raw_tsv = b"?s\n<http://ex/1>\n<http://ex/2>\n"

        class _FakeResp:
            status = 200

            def __init__(self, data: bytes) -> None:
                self._buf = io.BytesIO(data)

            def read(self, n: int = -1) -> bytes:
                read_sizes.append(n)
                return self._buf.read(n)

        fake_conn = mock.MagicMock()
        fake_conn.getresponse.return_value = _FakeResp(raw_tsv)
        with mock.patch("http.client.HTTPConnection", return_value=fake_conn):
            res = scale_streaming.stream_sparql_measure(
                "http://127.0.0.1:9999/sparql",
                "SELECT ?s WHERE { ?s ?p ?o }",
                "text/tab-separated-values",
                is_json=False,
                timeout_s=5.0,
            )
        self.assertEqual(res["status"], sc.STATUS_OK)
        self.assertEqual(res["rows"], 2)
        self.assertEqual(read_sizes[0], 1)
        self.assertGreater(read_sizes[1], 1)

    def test_async_compact_202_polling(self) -> None:
        import io
        import json

        class _FakeResp:
            def __init__(self, status: int, payload: dict[str, object]) -> None:
                self.status = status
                self._data = json.dumps(payload).encode("utf-8")

            def read(self) -> bytes:
                return self._data

            def __enter__(self) -> "_FakeResp":
                return self

            def __exit__(self, *_a: object) -> None:
                return None

        seq_ok = [
            _FakeResp(202, {"id": "t1", "state": "queued"}),
            _FakeResp(200, {"id": "t1", "state": "running"}),
            _FakeResp(200, {"id": "t1", "state": "done", "success": True}),
        ]
        with mock.patch("urllib.request.urlopen", side_effect=seq_ok):
            out = scale_write_churn._trigger_compact("http://127.0.0.1:1/$/compact/bench", 5.0, poll_interval_s=0.001)
        self.assertEqual(out["status"], sc.STATUS_OK)
        self.assertEqual(out["task_id"], "t1")

        seq_fail = [
            _FakeResp(202, {"id": "t2", "state": "queued"}),
            _FakeResp(200, {"id": "t2", "state": "failed", "message": "disk full"}),
        ]
        with mock.patch("urllib.request.urlopen", side_effect=seq_fail):
            out_fail = scale_write_churn._trigger_compact("http://127.0.0.1:1/$/compact/bench", 5.0, poll_interval_s=0.001)
        self.assertEqual(out_fail["status"], sc.STATUS_ERROR)
        self.assertIn("disk full", out_fail["note"])

    def test_shex_targeted_verdict_checks_exact_node_and_shape(self) -> None:
        import json
        node = "http://example.org/val/p/0"
        shape = "http://example.org/val/PersonShape"
        ok_body = json.dumps({
            "conforms": False,
            "results": [{
                "node": {"type": "uri", "value": node},
                "shape": {"type": "uri", "value": shape},
                "status": "nonconformant",
            }],
        })
        ok, err = scale_shacl_shex._verify_shex_targeted_verdict(
            ok_body, expected_node=node, expected_shape=shape
        )
        self.assertTrue(ok, msg=err)

        bad_node = json.dumps([{"node": "http://example.org/val/p/99", "shape": shape, "status": "nonconformant"}])
        ok, err = scale_shacl_shex._verify_shex_targeted_verdict(
            bad_node, expected_node=node, expected_shape=shape
        )
        self.assertFalse(ok)
        self.assertIn("node mismatch", err)

        bad_shape = json.dumps([{"node": node, "shape": "http://example.org/val/OtherShape", "status": "nonconformant"}])
        ok, err = scale_shacl_shex._verify_shex_targeted_verdict(
            bad_shape, expected_node=node, expected_shape=shape
        )
        self.assertFalse(ok)
        self.assertIn("shape mismatch", err)

        extra = json.dumps([
            {"node": node, "shape": shape, "status": "nonconformant"},
            {"node": "http://example.org/val/p/1", "shape": shape, "status": "conformant"},
        ])
        ok, err = scale_shacl_shex._verify_shex_targeted_verdict(
            extra, expected_node=node, expected_shape=shape
        )
        self.assertFalse(ok)
        self.assertIn("exactly 1", err)

        with_null = json.dumps([
            {"node": {"type": "uri", "value": node}, "shape": {"type": "uri", "value": shape}, "status": "nonconformant"},
            None,
        ])
        ok, err = scale_shacl_shex._verify_shex_targeted_verdict(
            with_null, expected_node=node, expected_shape=shape
        )
        self.assertFalse(ok)
        self.assertIn("exactly 1", err)

        literal_node = json.dumps([{
            "node": {"type": "literal", "value": node},
            "shape": {"type": "uri", "value": shape},
            "status": "nonconformant",
        }])
        ok, err = scale_shacl_shex._verify_shex_targeted_verdict(
            literal_node, expected_node=node, expected_shape=shape
        )
        self.assertFalse(ok)
        self.assertIn("node mismatch", err)

        bad_status = json.dumps([{
            "node": {"type": "uri", "value": node},
            "shape": {"type": "uri", "value": shape},
            "status": "conformant",
        }])
        ok, err = scale_shacl_shex._verify_shex_targeted_verdict(
            bad_status, expected_node=node, expected_shape=shape
        )
        self.assertFalse(ok)
        self.assertIn("status mismatch", err)


if __name__ == "__main__":
    unittest.main()
