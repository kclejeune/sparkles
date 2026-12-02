"""Tests of scripts/bench-bsbm/qmph.py: collecting driver runs and comparing their result counts.

    python3 -m unittest discover -s scripts/bench-tests
"""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
QMPH = os.path.join(SCRIPTS, "bench-bsbm", "qmph.py")
SPEC = importlib.util.spec_from_file_location("bsbm_qmph", QMPH)
qm = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(qm)


def driver_xml(avg, qmph=100.0, timeouts=0, runs=10):
    queries = "".join(
        f'<query nr="{nr}"><executecount>10</executecount><avgresults>{x}</avgresults>'
        f"<timeoutcount>{timeouts}</timeoutcount></query>"
        for nr, x in avg.items()
    )
    return (
        "<?xml version='1.0'?><bsbm><querymix><qmph>%s</qmph><querymixruns>%d</querymixruns>"
        "<actualtotalruntime>3.0</actualtotalruntime></querymix><queries>%s</queries></bsbm>" % (qmph, runs, queries)
    )


class QmphTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.out = os.path.join(self.dir.name, "qmph.json")

    def tearDown(self):
        self.dir.cleanup()

    def run_qmph(self, *args):
        return subprocess.run([sys.executable, "-I", QMPH, *args], capture_output=True, text=True, check=True)

    def add(self, engine, clients, avg, status=0, **kw):
        xml = os.path.join(self.dir.name, f"{engine}-{clients}.xml")
        with open(xml, "w") as f:
            f.write(driver_xml(avg, **kw))
        self.run_qmph(xml, self.out, engine, str(clients), "explore-mix", str(status))

    def result(self):
        with open(self.out) as f:
            return json.load(f)

    def test_add_records_average_results(self):
        self.add("a", 1, {"1": 5.0, "2": 0.0})
        run = self.result()["a"]["1"]
        self.assertEqual(run["status"], "ok")
        self.assertEqual(run["avgresults"], {"1": 5.0, "2": 0.0})

    def test_nonzero_exit_status_is_an_error(self):
        self.add("a", 1, {"1": 5.0}, status=255)
        self.assertEqual(self.result()["a"]["1"]["status"], "error")

    def test_missing_xml_is_an_error(self):
        self.run_qmph(os.path.join(self.dir.name, "nope.xml"), self.out, "a", "1", "explore-mix", "255")
        self.assertEqual(self.result()["a"]["1"]["status"], "error")

    def test_a_mix_that_was_not_run_keeps_its_reason_through_the_check(self):
        self.run_qmph(os.path.join(self.dir.name, "nope.xml"), self.out, "qlever", "1", "explore-mix", "1",
                      "HTTP 406 to Accept: application/rdf+xml")
        self.add("a", 1, {"1": 5.0})
        self.run_qmph("--check", self.out, "9")
        run = self.result()["qlever"]["1"]
        self.assertEqual(run["status"], "error")
        self.assertEqual(run["status_reasons"], ["HTTP 406 to Accept: application/rdf+xml"])

    def test_timeouts_are_recorded(self):
        self.add("a", 1, {"1": 5.0}, timeouts=2)
        run = self.result()["a"]["1"]
        self.assertEqual(run["status"], "timeout")
        self.assertIsNone(run["qmph"])
        self.assertEqual(run["failure_class"], "query-timeout")
        self.assertEqual(run["timed_out_queries"], ["1"])
        self.assertTrue(any("timeout" in r for r in run["status_reasons"]))

    def test_xml_latency_distribution_and_query_metrics_are_extracted(self):
        xml = os.path.join(self.dir.name, "full.xml")
        with open(xml, "w") as f:
            f.write(
                "<?xml version='1.0'?><bsbm><querymix>"
                "<qmph>18144.31</qmph><querymixruns>500</querymixruns>"
                "<minquerymixruntime>0.0947</minquerymixruntime>"
                "<maxquerymixruntime>0.3485</maxquerymixruntime>"
                "<cqet>0.19375</cqet><cqetg>0.18871</cqetg>"
                "<actualtotalruntime>99.205</actualtotalruntime></querymix>"
                "<queries><query nr='1'><executecount>500</executecount>"
                "<aqet>0.001740</aqet><aqetg>0.001642</aqetg><qps>561.28</qps>"
                "<minqet>0.000780</minqet><maxqet>0.004091</maxqet>"
                "<avgresults>2.99</avgresults><minresults>0</minresults><maxresults>10</maxresults>"
                "<timeoutcount>0</timeoutcount></query></queries></bsbm>"
            )
        self.run_qmph(xml, self.out, "oxigraph", "1", "explore-mix-select", "0")
        run = self.result()["oxigraph"]["1"]
        self.assertEqual(run["status"], "ok")
        self.assertAlmostEqual(run["mix_latency_ms"]["min_ms"], 94.7, places=1)
        self.assertAlmostEqual(run["mix_latency_ms"]["max_ms"], 348.5, places=1)
        self.assertAlmostEqual(run["mix_latency_ms"]["mean_ms"], 193.75, places=2)
        self.assertAlmostEqual(run["mix_latency_ms"]["geomean_ms"], 188.71, places=2)
        q1 = run["query_metrics"]["1"]
        self.assertEqual(q1["executecount"], 500)
        self.assertAlmostEqual(q1["aqet_ms"], 1.74, places=2)
        self.assertAlmostEqual(q1["min_ms"], 0.78, places=2)
        self.assertAlmostEqual(q1["max_ms"], 4.091, places=3)
        self.assertEqual((q1["minresults"], q1["maxresults"]), (0, 10))

    def test_driver_log_diagnostics_capture_progress_latencies_and_failure_classes(self):
        cases = [
            ("http507", "Query execution error:\nServer returned HTTP response code: 507 for URL: http://127.0.0.1/sparql\n",
             255, False, "error", "http-507-budget"),
            ("http503", "Query execution error:\nCould not execute query (HTTP response code: 503)\n",
             255, False, "error", "http-503-pool"),
            ("connrefused", "Query execution error:\njava.net.ConnectException: Connection refused\n\tat java.base/Net.connect(Net.java:1)\n",
             255, False, "error", "connection-refused"),
            ("wallbudget", "", -9, True, "timeout", "wall-budget-timeout"),
        ]
        for name, tail, exit_code, timed_out, expected_status, expected_class in cases:
            with self.subTest(case=name):
                log = os.path.join(self.dir.name, f"{name}.log")
                with open(log, "w") as f:
                    f.write(
                        "Thread 1: query mix -2: 0.00ms, total: 100.00ms\n"
                        "Thread 1: query mix -1: 0.00ms, total: 120.00ms\n"
                        "Warmup phase ended...\n"
                        "Thread 1: query mix 0: 500.00ms, total: 505.00ms\n"
                        "Thread 1: query mix 1: 1500.00ms, total: 1510.00ms\n"
                        "Thread 1: query mix 2: 2500.00ms, total: 2520.00ms\n"
                        + tail
                    )
                xml = os.path.join(self.dir.name, f"{name}.xml")
                reason = "the whole driver exceeded its 1800 second wall budget" if timed_out else f"the driver exited with status {exit_code}"
                qm.add(xml, self.out, name, "1", "bi-mix", exit_code, reason, timed_out=timed_out, log_path=log)
                run = self.result()[name]["1"]
                self.assertEqual(run["status"], expected_status)
                self.assertIsNone(run["qmph"])
                self.assertEqual(run["failure_class"], expected_class)
                self.assertEqual(run["completed_warmup_mixes"], 2)
                self.assertEqual(run["completed_measured_mixes"], 3)
                self.assertEqual(run["last_completed_measured_mix_index"], 2)
                self.assertAlmostEqual(run["mix_latency_ms"]["median_ms"], 1500.0, places=1)
                self.assertAlmostEqual(run["mix_latency_ms"]["max_ms"], 2500.0, places=1)
                if tail:
                    self.assertIn("error_excerpt", run)

    def test_zero_exit_valid_xml_with_logged_request_failures_invalidates_qmph(self):
        cases = [
            ("http507", "Query execution error:\nServer returned HTTP response code: 507 for URL: http://127.0.0.1/sparql\n",
             "http-507-budget"),
            ("http503", "Query execution error:\nCould not execute query (HTTP response code: 503)\n",
             "http-503-pool"),
            ("connrefused", "Query execution error:\njava.net.ConnectException: Connection refused\n",
             "connection-refused"),
        ]
        for name, tail, expected_class in cases:
            with self.subTest(case=name):
                xml = os.path.join(self.dir.name, f"{name}-ok.xml")
                with open(xml, "w") as f:
                    f.write(driver_xml({"1": 5.0}, qmph=12345.0, timeouts=0, runs=10))
                log = os.path.join(self.dir.name, f"{name}-ok.log")
                with open(log, "w") as f:
                    f.write("Thread 1: query mix 0: 100.00ms, total: 105.00ms\n" + tail)
                qm.add(xml, self.out, name, "1", "bi-mix", 0, None, log_path=log)
                run = self.result()[name]["1"]
                self.assertEqual(run["status"], "error")
                self.assertEqual(run["driver_status"], "error")
                self.assertIsNone(run["qmph"])
                self.assertEqual(run["failure_class"], expected_class)
                self.assertTrue(run.get("status_reasons"))
                # Health check afterwards must preserve the parsed cause rather than overwriting it.
                qm.unanswered(self.out, name, "1", "the server stopped answering during the driver run")
                after = self.result()[name]["1"]
                self.assertEqual(after["failure_class"], expected_class)
                self.assertIsNone(after["qmph"])

    def test_non_finite_xml_values_and_bad_optional_metrics_are_handled_safely(self):
        bad_xml = os.path.join(self.dir.name, "nan.xml")
        with open(bad_xml, "w") as f:
            f.write(
                "<?xml version='1.0'?><bsbm><querymix>"
                "<qmph>NaN</qmph><querymixruns>0</querymixruns>"
                "<actualtotalruntime>Infinity</actualtotalruntime></querymix></bsbm>"
            )
        qm.add(bad_xml, self.out, "naneng", "1", "bi-mix", 0)
        run = self.result()["naneng"]["1"]
        self.assertEqual(run["status"], "error")
        self.assertIsNone(run["qmph"])
        self.assertEqual(run["failure_class"], "invalid-xml")
        with open(self.out) as f:
            raw_text = f.read()
        self.assertNotIn("NaN", raw_text)
        self.assertNotIn("Infinity", raw_text)

        # Bad optional metric must not erase known timeout evidence.
        timeout_xml = os.path.join(self.dir.name, "badopt.xml")
        with open(timeout_xml, "w") as f:
            f.write(
                "<?xml version='1.0'?><bsbm><querymix>"
                "<qmph>100.0</qmph><querymixruns>10</querymixruns>"
                "<actualtotalruntime>3.0</actualtotalruntime></querymix>"
                "<queries><query nr='1'><executecount>10</executecount>"
                "<aqet>not-a-float</aqet><avgresults>5.0</avgresults>"
                "<timeoutcount>2</timeoutcount></query></queries></bsbm>"
            )
        qm.add(timeout_xml, self.out, "badopt", "1", "bi-mix", 0)
        to_run = self.result()["badopt"]["1"]
        self.assertEqual(to_run["status"], "timeout")
        self.assertEqual(to_run["timeouts"], 2)
        self.assertEqual(to_run["timed_out_queries"], ["1"])
        self.assertIsNone(to_run["qmph"])

        # Malformed, empty, child-containing, underscored or negative timeoutcount must never publish QMpH.
        for label, tc_xml in (
            ("broken", "<timeoutcount>broken</timeoutcount>"),
            ("neg", "<timeoutcount>-1</timeoutcount>"),
            ("empty", "<timeoutcount/>"),
            ("ws", "<timeoutcount>   </timeoutcount>"),
            ("child", "<timeoutcount><x/></timeoutcount>"),
            ("underscore", "<timeoutcount>0_0</timeoutcount>"),
        ):
            with self.subTest(bad_tc=label):
                bad_tc_xml = os.path.join(self.dir.name, f"badtc-{label}.xml")
                with open(bad_tc_xml, "w") as f:
                    f.write(
                        "<?xml version='1.0'?><bsbm><querymix>"
                        "<qmph>3600.0</qmph><querymixruns>10</querymixruns>"
                        "<actualtotalruntime>3.0</actualtotalruntime></querymix>"
                        f"<queries><query nr='1'><executecount>10</executecount><avgresults>5.0</avgresults>"
                        f"{tc_xml}</query></queries></bsbm>"
                    )
                qm.add(bad_tc_xml, self.out, f"badtc-{label}", "1", "bi-mix", 0)
                r = self.result()[f"badtc-{label}"]["1"]
                self.assertEqual(r["status"], "error")
                self.assertEqual(r["failure_class"], "invalid-xml")
                self.assertIsNone(r["qmph"])

        mixed_tc_xml = os.path.join(self.dir.name, "mixedtc.xml")
        with open(mixed_tc_xml, "w") as f:
            f.write(
                "<?xml version='1.0'?><bsbm><querymix>"
                "<qmph>3600.0</qmph><querymixruns>10</querymixruns>"
                "<actualtotalruntime>3.0</actualtotalruntime></querymix>"
                "<queries>"
                "<query nr='1'><executecount>10</executecount><avgresults>5.0</avgresults><timeoutcount>broken</timeoutcount></query>"
                "<query nr='2'><executecount>10</executecount><avgresults>5.0</avgresults><timeoutcount>3</timeoutcount></query>"
                "</queries></bsbm>"
            )
        qm.add(mixed_tc_xml, self.out, "mixedtc", "1", "bi-mix", 0)
        mr = self.result()["mixedtc"]["1"]
        self.assertEqual(mr["status"], "timeout")
        self.assertEqual(mr["timeouts"], 3)
        self.assertEqual(mr["timed_out_queries"], ["2"])
        self.assertIsNone(mr["qmph"])

        # Oversized decimal timeoutcount (>4300 digits) must not abort the loop before or after a valid timeout.
        huge = "9" * 4301
        q_huge = f"<query nr='1'><executecount>10</executecount><avgresults>5.0</avgresults><timeoutcount>{huge}</timeoutcount></query>"
        q_valid_to = "<query nr='2'><executecount>10</executecount><avgresults>5.0</avgresults><timeoutcount>3</timeoutcount></query>"
        for tag, queries_xml in (("huge_first", q_huge + q_valid_to), ("huge_second", q_valid_to + q_huge)):
            huge_xml = os.path.join(self.dir.name, f"{tag}.xml")
            with open(huge_xml, "w") as f:
                f.write(
                    "<?xml version='1.0'?><bsbm><querymix>"
                    "<qmph>1000</qmph><querymixruns>10</querymixruns>"
                    f"<actualtotalruntime>3.0</actualtotalruntime></querymix><queries>{queries_xml}</queries></bsbm>"
                )
            qm.add(huge_xml, self.out, tag, "1", "bi-mix", 0)
            hr = self.result()[tag]["1"]
            self.assertEqual(hr["status"], "timeout", tag)
            self.assertEqual(hr["failure_class"], "query-timeout", tag)
            self.assertEqual(hr["timeouts"], 3, tag)
            self.assertEqual(hr["timed_out_queries"], ["2"], tag)
            self.assertIsNone(hr["qmph"], tag)

        huge_only_xml = os.path.join(self.dir.name, "huge_only.xml")
        with open(huge_only_xml, "w") as f:
            f.write(
                "<?xml version='1.0'?><bsbm><querymix>"
                "<qmph>1000</qmph><querymixruns>10</querymixruns>"
                f"<actualtotalruntime>3.0</actualtotalruntime></querymix><queries>{q_huge}</queries></bsbm>"
            )
        qm.add(huge_only_xml, self.out, "huge_only", "1", "bi-mix", 0)
        ho = self.result()["huge_only"]["1"]
        self.assertEqual(ho["status"], "error")
        self.assertEqual(ho["failure_class"], "invalid-xml")
        self.assertIsNone(ho["qmph"])

    def test_mix_latency_percentiles_match_xml_mix_execution_population(self):
        xml = os.path.join(self.dir.name, "pop.xml")
        with open(xml, "w") as f:
            f.write(
                "<?xml version='1.0'?><bsbm><querymix>"
                "<qmph>18000</qmph><querymixruns>3</querymixruns>"
                "<minquerymixruntime>0.100</minquerymixruntime>"
                "<maxquerymixruntime>0.300</maxquerymixruntime>"
                "<cqet>0.200</cqet><actualtotalruntime>0.650</actualtotalruntime>"
                "</querymix><queries></queries></bsbm>"
            )
        log = os.path.join(self.dir.name, "pop.log")
        with open(log, "w") as f:
            f.write(
                "Thread 1: query mix 0: 100.00ms, total: 150.00ms\n"
                "Thread 1: query mix 1: 200.00ms, total: 250.00ms\n"
                "Thread 1: query mix 2: 300.00ms, total: 350.00ms\n"
            )
        qm.add(xml, self.out, "pop", "1", "explore-mix-select", 0, log_path=log)
        lat = self.result()["pop"]["1"]["mix_latency_ms"]
        self.assertAlmostEqual(lat["min_ms"], 100.0, places=2)
        self.assertAlmostEqual(lat["median_ms"], 200.0, places=2)
        self.assertAlmostEqual(lat["max_ms"], 300.0, places=2)
        self.assertAlmostEqual(lat["mean_ms"], 200.0, places=2)

    def test_a_reason_survives_valid_xml_and_check(self):
        xml = os.path.join(self.dir.name, "driver.xml")
        with open(xml, "w") as f:
            f.write(driver_xml({"1": 5.0}))
        self.run_qmph(xml, self.out, "a", "1", "bi-mix", "137", "driver was killed")
        self.run_qmph("--check", self.out)
        run = self.result()["a"]["1"]
        self.assertEqual(run["status"], "error")
        self.assertEqual(run["status_reasons"], ["driver was killed"])
        self.assertIsNone(run["qmph"])

    def test_a_wall_timeout_survives_every_xml_state_and_check(self):
        xml = os.path.join(self.dir.name, "driver.xml")
        for body in (None, "<unfinished", driver_xml({"1": 5.0})):
            with self.subTest(body=body):
                if os.path.exists(xml):
                    os.unlink(xml)
                if body is not None:
                    with open(xml, "w") as f:
                        f.write(body)
                qm.add(xml, self.out, "a", "1", "bi-mix", -9,
                       "whole driver budget exceeded", timed_out=True)
                self.run_qmph("--check", self.out)
                run = self.result()["a"]["1"]
                self.assertEqual(run["status"], "timeout")
                self.assertEqual(run["driver_status"], "timeout")
                self.assertEqual(run["status_reasons"], ["whole driver budget exceeded"])
                self.assertIsNone(run["qmph"])

    def test_check_flags_the_run_that_differs(self):
        self.add("a", 1, {"1": 5.0, "2": 7.0})
        self.add("a", 4, {"1": 5.0, "2": 7.0})
        self.add("b", 1, {"1": 5.0, "2": 0.0}, qmph=9999.0)
        self.add("c", 1, {"1": 5.0, "2": 7.0})
        self.run_qmph("--check", self.out)
        d = self.result()
        self.assertEqual(d["a"]["1"]["status"], "ok")
        self.assertEqual(d["a"]["4"]["status"], "ok")
        self.assertEqual(d["c"]["1"]["status"], "ok")
        self.assertEqual(d["b"]["1"]["status"], "answer-disagreement")
        self.assertEqual(d["b"]["1"]["disagreeing_queries"], ["2"])

    def test_check_skips_the_named_queries(self):
        self.add("a", 1, {"1": 5.0, "9": 7.0})
        self.add("a", 4, {"1": 5.0, "9": 7.0})
        self.add("b", 1, {"1": 5.0, "9": 100.0})
        self.run_qmph("--check", self.out, "9")
        self.assertEqual(self.result()["b"]["1"]["status"], "ok")

    def test_check_leaves_agreeing_runs_and_ties_alone(self):
        self.add("a", 1, {"1": 5.0})
        self.add("b", 1, {"1": 6.0})
        self.run_qmph("--check", self.out)
        d = self.result()
        self.assertEqual(d["a"]["1"]["status"], "ok")
        self.assertEqual(d["b"]["1"]["status"], "ok")

    def test_failed_runs_do_not_vote(self):
        self.add("e1", 1, {"1": 0.0}, status=255)
        self.add("e1", 4, {"1": 0.0}, status=255)
        self.add("e2", 1, {"1": 20.0})
        self.run_qmph("--check", self.out)
        d = self.result()
        self.assertEqual(d["e2"]["1"]["status"], "ok")
        for c in ("1", "4"):
            self.assertEqual(d["e1"][c]["status"], "error")
            self.assertNotIn("disagreeing_queries", d["e1"][c])

    def test_a_timeout_keeps_its_status(self):
        self.add("a", 1, {"1": 5.0})
        self.add("b", 1, {"1": 5.0})
        self.add("c", 1, {"1": 0.0}, timeouts=1)
        self.run_qmph("--check", self.out)
        self.assertEqual(self.result()["c"]["1"]["status"], "timeout")

    def test_a_recheck_clears_a_stale_label(self):
        self.add("a", 1, {"1": 5.0})
        self.add("b", 1, {"1": 5.0})
        self.add("c", 1, {"1": 0.0})
        self.run_qmph("--check", self.out)
        self.assertEqual(self.result()["c"]["1"]["status"], "answer-disagreement")
        self.add("a", 1, {"1": 0.0})
        self.add("b", 1, {"1": 0.0})
        self.run_qmph("--check", self.out)
        c = self.result()["c"]["1"]
        self.assertEqual(c["status"], "ok")
        self.assertNotIn("disagreeing_queries", c)

    def test_an_engine_votes_once(self):
        for clients in (1, 4, 16):
            self.add("A", clients, {"1": 0.0})
        self.add("B", 1, {"1": 5.0})
        self.add("C", 1, {"1": 5.0})
        self.run_qmph("--check", self.out)
        d = self.result()
        for clients in ("1", "4", "16"):
            self.assertEqual(d["A"][clients]["status"], "answer-disagreement")
        self.assertEqual(d["B"]["1"]["status"], "ok")
        self.assertEqual(d["C"]["1"]["status"], "ok")

    def test_runs_with_different_mix_counts_are_not_compared(self):
        self.add("a", 1, {"1": 5.0}, runs=10)
        self.add("b", 1, {"1": 0.0}, runs=20)
        self.add("c", 1, {"1": 0.0}, runs=20)
        self.run_qmph("--check", self.out)
        d = self.result()
        self.assertEqual(d["a"]["1"]["status"], "ok")
        self.assertEqual(d["b"]["1"]["status"], "ok")

    def test_two_engines_that_disagree_are_a_tie_and_neither_is_flagged(self):
        self.add("a", 1, {"1": 5.0})
        self.add("a", 4, {"1": 5.0})
        self.add("b", 1, {"1": 0.0})
        self.run_qmph("--check", self.out)
        d = self.result()
        self.assertEqual(d["a"]["1"]["status"], "ok")
        self.assertEqual(d["b"]["1"]["status"], "ok")

    def test_averages_that_differ_in_the_last_digit_agree(self):
        for e in ("a", "b", "c"):
            self.add(e, 1, {"5": 4.99, "8": 4.32})
            self.add(e, 4, {"5": 5.0, "8": 4.33})
        self.add("d", 1, {"5": 5.0, "8": 0.0})
        self.run_qmph("--check", self.out)
        d = self.result()
        for e in ("a", "b", "c"):
            self.assertEqual((d[e]["1"]["status"], d[e]["4"]["status"]), ("ok", "ok"))
        self.assertEqual(d["d"]["1"]["status"], "answer-disagreement")
        self.assertEqual(d["d"]["1"]["disagreeing_queries"], ["8"])

    def test_overlapping_equally_supported_values_leave_the_query_undecided(self):
        for e, x in (("a", 100.0), ("b", 101.0), ("c", 102.0), ("d", 103.0)):
            self.add(e, 1, {"1": x})
        self.run_qmph("--check", self.out)
        d = self.result()
        for e in "abcd":
            self.assertEqual(d[e]["1"]["status"], "ok", e)

    def test_one_engine_still_checks_its_runs_against_each_other(self):
        self.add("a", 1, {"1": 5.0})
        self.add("a", 4, {"1": 5.0})
        self.add("a", 16, {"1": 0.0})
        self.run_qmph("--check", self.out)
        d = self.result()["a"]
        self.assertEqual(d["16"]["status"], "answer-disagreement")
        self.assertEqual(d["1"]["status"], "ok")


if __name__ == "__main__":
    unittest.main()
