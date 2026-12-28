# rdflib's own tests

`test/`, `examples/` and `LICENSE` are copied unchanged from
[rdflib 7.6.0](https://github.com/RDFLib/rdflib/tree/7.6.0), under its BSD 3-Clause license.
`../test_rdflib_conformance.py` runs them with Sparkles as rdflib's default store, and
`requirements-test.txt` pins the same rdflib version.

The copy holds the tests that read and write through a store. These are the tests of
`Graph`, `ConjunctiveGraph`, `Dataset`, N3 formulae, namespace bindings, SPARQL queries and
SPARQL updates, with the data and helpers that they open. It leaves out the tests of rdflib's parsers,
serializers, namespace classes and query algebra, the tests of its other stores, and the
tests that need the network. Three groups concern behaviour that Sparkles does not share.

- `test_issue1160.py` expects `FROM NAMED` to load a graph from the web. Sparkles reads the
  graphs of the dataset.
- `test_issue893.py` pickles a whole dataset. A Sparkles dataset is a handle to native memory or
  a directory, and has no pickle.
- `test_store/test_nodepickler.py` and `test_store_memorystore.py` test classes of rdflib.

`sparkles_plugin.py` sets up the environment, and `exclusions.py` lists each test that
differs, with its reason. To move to another rdflib version, copy the same files from its
source, change the version in `requirements-test.txt` and `test_rdflib_conformance.py`, and
review the exclusions that the run reports.

## Federated queries

Three dedicated modules adapt [rdflib 7.6.0's SERVICE tests](https://github.com/RDFLib/rdflib/blob/7.6.0/test/test_sparql/test_service.py)
under the same license. The normal `mise run py:test` run includes
[`test_service.py`](../test_service.py). A loopback server supplies the upstream mock
bindings and invalid response. The assertions account for Sparkles' normalization of
`xsd:string`, remote blank node scope and `ServiceError` for malformed responses.
The suite also checks correlation, `SILENT`, redirects and refusals without HTTP requests.

[`test_service_offline.py`](../test_service_offline.py) runs the ten DBpedia queries
against a loopback server in the same suite. The server evaluates each received
subquery over a fixed graph. It serves XML after an HTTP 301 redirect and JSON
for direct requests. The node types case expects the RDF 1.1 plain string form
and checks the duplicate language-tagged literal.

[`test_service_network.py`](../test_service_network.py) runs the same queries
once each with a store restricted to `dbpedia.org`. Four queries use the upstream
HTTP URL and six use HTTPS. The results depend on the live endpoint and its data.
The node types test retains rdflib's distinction between a plain literal and one
typed as `xsd:string`, which Sparkles normalizes to the plain form. These tests are
skipped whenever `CI` is set and otherwise require an explicit opt-in.

```sh
SPARKLES_TEST_NETWORK=1 mise run --force py:test -- -k test_service_network
```
