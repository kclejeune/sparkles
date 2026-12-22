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


if __name__ == "__main__":
    unittest.main()
