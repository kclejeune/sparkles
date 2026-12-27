"""rdflib's own test suite on the rdflib store plugin. Skipped without rdflib.

`rdflib_upstream` holds the unmodified upstream tests. They run in one separate process,
since its plugin makes Sparkles the default store of every rdflib graph in that process.
Each upstream module is then one test here, which fails with the reports of its failures.
"""

from __future__ import annotations

import os
import subprocess
import sys
import xml.etree.ElementTree as ET
from collections import defaultdict
from pathlib import Path

import pytest
from conftest import optional_dependency

rdflib = optional_dependency("rdflib")

UPSTREAM = Path(__file__).parent / "rdflib_upstream"
UPSTREAM_VERSION = "7.6.0"
MODULES = sorted(
    path.relative_to(UPSTREAM).with_suffix("").as_posix() for path in (UPSTREAM / "test").glob("test_*/test_*.py")
)

pytestmark = pytest.mark.skipif(
    rdflib.__version__ != UPSTREAM_VERSION,
    reason=f"the upstream tests are those of rdflib {UPSTREAM_VERSION}",
)


@pytest.fixture(scope="module")
def upstream(tmp_path_factory: pytest.TempPathFactory) -> dict[str, list[ET.Element]]:
    """The JUnit test cases of the upstream run, by upstream module."""
    tmp = tmp_path_factory.mktemp("rdflib-upstream")
    report = tmp / "report.xml"
    # the bindings under test may come from this process's path and not its environment
    path = os.pathsep.join([str(UPSTREAM), *(p for p in sys.path if p and p != str(UPSTREAM.parent))])
    command = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "-p", "sparkles_plugin"]
    command += ["-c", os.devnull, "--rootdir", str(UPSTREAM), "--basetemp", str(tmp / "work")]
    # upstream marks the tests that need the network, and its own use of deprecated names
    # fills the output with warnings
    command += ["-m", "not webtest", "-W", "ignore", "--junitxml", str(report), "test"]
    env = {**os.environ, "PYTHONPATH": path, "PYTHONDONTWRITEBYTECODE": "1"}
    env.pop("PYTEST_ADDOPTS", None)
    run = subprocess.run(command, cwd=UPSTREAM, env=env, capture_output=True, text=True, timeout=600)
    # 0 is a pass and 1 is a run with failures, which the tests below report by module
    assert run.returncode in (0, 1), run.stdout + run.stderr
    cases = defaultdict(list)
    for case in ET.parse(report).iter("testcase"):
        name = case.get("classname", "").replace(".", "/")
        module = next((m for m in MODULES if name == m or name.startswith(m + "/")), name)
        cases[module].append(case)
    return cases


def test_every_upstream_module_runs(upstream: dict[str, list[ET.Element]]) -> None:
    assert sorted(upstream) == MODULES


@pytest.mark.parametrize("module", MODULES)
def test_upstream(module: str, upstream: dict[str, list[ET.Element]]) -> None:
    cases = upstream[module]
    failures = [
        f"{case.get('name')}: {result.text}"
        for case in cases
        for result in case
        if result.tag in ("failure", "error")
    ]
    assert not failures, "\n\n".join(failures)
    # an upstream module whose every test was skipped would prove nothing
    assert any(len(case) == 0 or all(r.tag.startswith("system-") for r in case) for case in cases)
