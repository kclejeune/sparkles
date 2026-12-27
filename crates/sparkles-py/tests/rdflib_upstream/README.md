# rdflib's own tests

`test/`, `examples/` and `LICENSE` are copied unchanged from
[rdflib 7.6.0](https://github.com/RDFLib/rdflib/tree/7.6.0), under its BSD 3-Clause license.
`../test_rdflib_conformance.py` runs them with Sparkles as rdflib's default store, and
`requirements-test.txt` pins the same rdflib version.

The copy holds the tests that read and write through a store. These are the tests of
`Graph`, `ConjunctiveGraph`, `Dataset`, N3 formulae, namespace bindings, SPARQL queries and
SPARQL updates, with the data and helpers that they open. It leaves out the tests of rdflib's parsers,
serializers, namespace classes and query algebra, the tests of its other stores, and the
tests that need the network. Four groups concern behaviour that Sparkles does not share.

- The tests of `SERVICE` expect every query to reach remote endpoints. The Python
  bindings refuse `SERVICE`.
- `test_issue1160.py` expects `FROM NAMED` to load a graph from the web. Sparkles reads the
  graphs of the dataset.
- `test_issue893.py` pickles a whole dataset. A Sparkles dataset is a handle to native memory or
  a directory, and has no pickle.
- `test_store/test_nodepickler.py` and `test_store_memorystore.py` test classes of rdflib.

`sparkles_plugin.py` sets up the environment, and `exclusions.py` lists each test that
differs, with its reason. To move to another rdflib version, copy the same files from its
source, change the version in `requirements-test.txt` and `test_rdflib_conformance.py`, and
review the exclusions that the run reports.
