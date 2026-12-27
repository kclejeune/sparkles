"""The pytest plugin that runs rdflib's own tests on Sparkles.

`test_rdflib_conformance.py` loads it with `-p sparkles_plugin` in a separate process, since
it changes rdflib for the whole process. The upstream test files stay unmodified. The
plugin makes three changes to the environment they run in.

- `Sparkles` is a registered store, and it is also rdflib's `default` store, so that a plain
  `Graph()`, `Dataset()` or `ConjunctiveGraph()` in a test is held by Sparkles.
- Upstream names some resources with bare words such as `URIRef("pizza")`. These are relative
  IRIs, which RDF does not allow and Sparkles refuses, so a bare word becomes an
  absolute IRI.
- Some upstream tests open one path for several graphs at once. A Sparkles directory has one
  owner, so a path that is already open gets a directory of its own.

`exclusions.py` names each test that asserts something other than the store contract. Those
run as strict expected failures, so that one which starts to pass is reported.
"""

from __future__ import annotations

import re
import tempfile

import exclusions
import pytest
import rdflib.plugin
import rdflib.term
from rdflib.store import Store

import sparkles
from sparkles.rdflib import SparklesStore

_BARE_WORD = re.compile(r"[A-Za-z][A-Za-z0-9_-]*\Z")
_new_uriref = rdflib.term.URIRef.__new__


def _absolute_uriref(cls, value, base=None):
    if base is None and isinstance(value, str) and _BARE_WORD.match(value):
        value = "http://bare-word.example/" + value
    return _new_uriref(cls, value, base)


class UpstreamStore(SparklesStore):
    def open(self, configuration, create=False):
        try:
            return super().open(configuration, create)
        except sparkles.DatasetLockedError:
            return super().open(tempfile.mkdtemp(dir=configuration), create)


class DefaultStore(UpstreamStore):
    """A class of its own, because the upstream tests that run on every store plugin take
    each plugin class once, under any one of its names."""


rdflib.term.URIRef.__new__ = _absolute_uriref
rdflib.plugin.register("Sparkles", Store, __name__, "UpstreamStore")
rdflib.plugin.register("default", Store, __name__, "DefaultStore")


def pytest_collection_modifyitems(items):
    used = set()
    modules = {item.nodeid.split("::")[0] for item in items}
    for item in items:
        for prefix, reason in exclusions.EXCLUDED.items():
            if item.nodeid == prefix or item.nodeid.startswith(prefix + "["):
                used.add(prefix)
                item.add_marker(pytest.mark.xfail(reason=reason, strict=True))
    stale = [p for p in exclusions.EXCLUDED if p.split("::")[0] in modules and p not in used]
    if stale:
        raise pytest.UsageError(f"exclusions that name no test: {stale}")
