"""The type stubs match the compiled module (A14, first half). Skipped without mypy, unless
SPARKLES_PY_TEST_DEPS=required."""

from __future__ import annotations

import os
import site
import subprocess
import sys
from pathlib import Path

import sparkles
from conftest import optional_dependency

optional_dependency("mypy")


def test_stubtest(tmp_path: Path) -> None:
    env = dict(os.environ, MYPY_CACHE_DIR=str(tmp_path / "mypy-cache"))
    # runtime names the stubs leave out on purpose: the unpickling helper and the
    # module's generated __all__
    allowlist = tmp_path / "allowlist.txt"
    allowlist.write_text("sparkles._sparkles._literal\nsparkles._sparkles.__all__\n")
    # the package directory the tests import (the build in target/py or an installation)
    env["PYTHONPATH"] = os.pathsep.join(
        [str(Path(sparkles.__file__).parent.parent), env.get("PYTHONPATH", "")]
    )
    r = subprocess.run(
        [
            sys.executable,
            "-m",
            "mypy.stubtest",
            "sparkles",
            "--allowlist",
            str(allowlist),
        ],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )
    assert r.returncode == 0, r.stdout + r.stderr


def test_package_exports() -> None:
    for name in sparkles.__all__:
        assert hasattr(sparkles, name), name
    assert (Path(sparkles.__file__).parent / "py.typed").exists()


def test_async_consumer_types(tmp_path: Path) -> None:
    """An installed package accepts async use and refuses synchronous misuse."""
    source = tmp_path / "async_consumer.py"
    source.write_text(
        "from sparkles import QuerySolutions, QuerySolution, QueryTriples, Quad, UpdateStats, aio\n"
        "from sparkles import administration as admin, http\n"
        "async def consume() -> None:\n"
        "    async with aio.Dataset() as ds:\n"
        "        rows: QuerySolutions = await ds.select('SELECT * {}')\n"
        "        changed: UpdateStats = await ds.update('INSERT DATA {}')\n"
        "        async with (await ds.select_cursor('SELECT * {}')) as cursor:\n"
        "            async for row in cursor:\n"
        "                selected: QuerySolution = row\n"
        "        async with (await ds.graph_cursor('CONSTRUCT {} WHERE {}')) as graph:\n"
        "            async for quad in graph:\n"
        "                item: Quad = quad\n"
        "        async with ds.transaction() as tx:\n"
        "            staged: UpdateStats = await tx.update('INSERT DATA {}')\n"
        "            hosts = ['data.example.org']\n"
        "            tx_rows: QuerySolutions = await tx.select(\n"
        "                'SELECT * {}', allow_service=True, service_allowlist=hosts, allow_private_service=False)\n"
        "            tx_answer: bool = await tx.ask(\n"
        "                'ASK {}', allow_service=True, service_allowlist=hosts, allow_private_service=False)\n"
        "            tx_graph: QueryTriples = await tx.construct(\n"
        "                'CONSTRUCT {} WHERE {}', allow_service=True, service_allowlist=hosts, allow_private_service=False)\n"
        "            private = await tx.algorithm_stats({'algorithm': 'wcc'})\n"
        "        summary = await ds.algorithms.stats({'algorithm': 'wcc'}, at=1)\n"
        "        clone: aio.Dataset = await ds.clone_to_memory()\n"
        "        await clone.aclose()\n"
        "        mapped = await ds.mappings.run('people', replace=True)\n"
        "        pq: aio.PreparedQuery = await ds.prepare('SELECT ?s WHERE { ?s ?p ?o }')\n"
        "        pq_rows: QuerySolutions = await pq.select()\n"
        "        loaded: int = await ds.load('<urn:s> <urn:p> <urn:o> .', 'ntriples')\n"
        "        dumped: bytes | None = await ds.dump(format='ntriples')\n"
        "        snaps = await ds.snapshots.list()\n"
        "        comp = await ds.compact()\n"
        "        report: admin.SchemaReport = await ds.schema.report()\n"
        "        quota: admin.QuotaStatus = await ds.settings.quota.get()\n"
        "        async with await ds.quad_cursor() as scan:\n"
        "            found: Quad = await anext(scan)\n"
        "    async with http.AsyncDataset('https://example.org', 'demo') as client:\n"
        "        receipt: http.Receipt = await client.update('INSERT DATA {}')\n"
        "        preview: http.Preview = await client.preview_update('INSERT DATA {}')\n"
    )
    env = dict(
        os.environ,
        MYPY_CACHE_DIR=str(tmp_path / "mypy-cache"),
    )
    env.pop("MYPYPATH", None)
    package_parent = Path(sparkles.__file__).resolve().parent.parent
    if package_parent not in {Path(path).resolve() for path in site.getsitepackages()}:
        # Source-assembled packages need an explicit path. Installed PEP561
        # packages use normal lookup; mypy refuses site-packages on MYPYPATH.
        env["MYPYPATH"] = str(package_parent)
    command = [sys.executable, "-m", "mypy", "--no-incremental", str(source)]
    result = subprocess.run(
        command, capture_output=True, text=True, env=env, check=False, timeout=30
    )
    assert result.returncode == 0, result.stdout + result.stderr
    source.write_text(
        "from sparkles import aio\n"
        "async def wrong(ds: aio.Dataset, cursor: aio.QueryCursor) -> None:\n"
        "    await ds.select(123)\n"
        "    await ds.settings.quota.set(max_bytes='bad')\n"
        "    unknown = (await ds.schema.report())['missing']\n"
        "    for row in cursor:\n"
        "        pass\n"
        "    with ds:\n"
        "        pass\n"
    )
    result = subprocess.run(
        command, capture_output=True, text=True, env=env, check=False, timeout=30
    )
    assert result.returncode == 1, result.stdout + result.stderr
    assert 'Argument 1 to "select"' in result.stdout
    assert 'Argument "max_bytes"' in result.stdout
    assert 'has no key "missing"' in result.stdout
    assert 'has no attribute "__iter__"' in result.stdout
    assert 'has no attribute "__enter__"' in result.stdout


def test_branch_update_note_types(tmp_path: Path) -> None:
    """Branches.update accepts omitted, str, and None note arguments and rejects invalid types."""
    source = tmp_path / "branch_note_types.py"
    source.write_text(
        "from sparkles import Dataset\n"
        "def check(ds: Dataset) -> None:\n"
        "    ds.branches.update('work')\n"
        "    ds.branches.update('work', protected=True)\n"
        "    ds.branches.update('work', note='text')\n"
        "    ds.branches.update('work', note=None)\n"
        "    ds.branches.update('work', protected=False, note=None, new_name='next')\n"
    )
    env = dict(
        os.environ,
        MYPY_CACHE_DIR=str(tmp_path / "mypy-cache"),
    )
    env.pop("MYPYPATH", None)
    package_parent = Path(sparkles.__file__).resolve().parent.parent
    if package_parent not in {Path(path).resolve() for path in site.getsitepackages()}:
        env["MYPYPATH"] = str(package_parent)
    command = [sys.executable, "-m", "mypy", "--no-incremental", str(source)]
    result = subprocess.run(
        command, capture_output=True, text=True, env=env, check=False, timeout=30
    )
    assert result.returncode == 0, result.stdout + result.stderr

    source.write_text(
        "from sparkles import Dataset\n"
        "def wrong(ds: Dataset) -> None:\n"
        "    ds.branches.update('work', note=123)\n"
        "    ds.branches.update('work', note=...)\n"
    )
    result = subprocess.run(
        command, capture_output=True, text=True, env=env, check=False, timeout=30
    )
    assert result.returncode == 1, result.stdout + result.stderr
    assert 'Argument "note" to "update" of "Branches"' in result.stdout
    assert "ellipsis" in result.stdout.lower()
