# P01: Python bindings

> **Status:** implemented in part (Phase 1, most of Phase 2)
>
> **Phases:** Phase 1 shipped. It is the `sparkles-py` crate and the `sparkles` Python
> package. It covers datasets, loading, SPARQL, terms, quad access, transactions, dumps,
> compaction, reasoning and SHACL and ShEx validation, with type stubs, a pytest suite,
> `mise run py:test` and `py:build`, and a flake check. Phase 2, listed in §9, shipped
> except for publication and the PyPy and free-threaded wheels. The
> [Outcome](#outcome) lists what it added.
>
> **User docs:** [Usage: Python](../USAGE.md#python) ·
> [Features](../integrations/README.md#libraries-and-bindings) ·
> [Known limitations](../guides-limitations.md#libraries-server-and-operations) · [Comparison](../COMPARISON.md#vs-oxigraph) ·
> [Development](../DEVELOPMENT.md#python-bindings)
>
> This is the design as written before implementation. The [Outcome](#outcome) section at
> the end records how it landed.

This spec's sources are the Sparkles code, the public documentation of
PyO3 and maturin, the Python packaging PEPs, and the documented Python APIs of pyoxigraph
(MIT OR Apache-2.0) and rdflib (BSD-3-Clause). pyoxigraph and rdflib were used as prior art
for the shape of the API and for the term model Python users expect. No code was copied
from either project.

The bindings depend on these parts of Sparkles:

* the embedded API in `crates/sparkles/src/dataset.rs` (`Dataset`, `Transaction`,
  `Solutions`);
* `sparkles::sparql::{query, QueryOptions, QueryResult}` and
  `sparkles::sparql::update`;
* `sparkles::io` (`Source`, `RdfFormat`, `format_for_path`, `parse_to_vec`) and
  `sparkles::codec` for compressed inputs and dumps;
* the public entry points of `sparkles-reasoner`, `sparkles-shacl` and `sparkles-shex`.

It closes the known gap "Embedding: Sparkles is Rust only" in
[known limitations](../guides-limitations.md#libraries-server-and-operations) for Python, and the Embedding row of the
Oxigraph comparison in [COMPARISON.md](../COMPARISON.md).

P06 Phase 2 replaced the flat administration methods that this spec and its Outcome
name, such as `reason`, `validate_shacl`, `set_retention` and `enable_text`, with native
property handles, and it kept no aliases. The table in
[Names after P06](#names-after-p06) maps each of them to its handle. See
[P06](P06-library-admin-api.md#9-phase-2-closing-the-python-gaps) and the current
[Python guide](../USAGE.md#python) for the full surface.

## 1. Summary, goals, non-goals

Sparkles can be embedded in Rust programs only. Python is where most RDF tooling,
notebooks and data pipelines live, and pyoxigraph shows that a Rust store with a small
Python API is useful there. This spec adds a Python package, `sparkles`, built from a new
crate `crates/sparkles-py` with PyO3 and maturin. The package opens persistent or
in-memory datasets, loads files and strings, runs SPARQL queries and updates, reads and
writes quads as Python term objects, and exposes transactions, dumps, compaction,
reasoning and validation.

**Goals**

* **One process, no server.** The package links the engine. A Python program needs
  neither a running `sparkles serve` nor HTTP.
* **A familiar shape.** The term classes, `Dataset.query`, `load`, `dump` and
  `quads_for_pattern` follow pyoxigraph's names and signatures where Sparkles has the
  same concept, so code moves between the two with small changes. Terms convert to and
  from rdflib terms.
* **The GIL is released for the work.** Queries, updates, loads, dumps, compaction,
  reasoning and validation run without the GIL, so other Python threads keep running and
  several threads can query one dataset in parallel.
* **Results stream to Python.** Iterating a SELECT result or a quad pattern decodes terms
  and creates Python objects one item at a time. Quad patterns read the index in batches
  and never collect the whole match.
* **Pythonic errors.** Every engine error becomes an exception in one hierarchy rooted at
  `sparkles.SparklesError`. The classes also derive from the matching built-in exception,
  such as `SyntaxError`, `ValueError` or `TimeoutError`.
* **Typed.** The package ships `.pyi` stubs and a `py.typed` marker (PEP 561), and the
  stubs are checked against the compiled module.
* **One wheel per platform.** Wheels use the stable ABI (abi3) for CPython 3.10 and
  later, so one wheel serves every supported CPython on a platform.

**Non-goals**

* **The HTTP server and CLI from Python.** `sparkles serve` stays a separate binary. A
  Python client for a remote server is a SPARQL client concern and is left to existing
  libraries such as SPARQLWrapper. A client in the Python package for a remote server is
  outside the design of this spec, and [ROADMAP](../ROADMAP.md) item 468 plans it in this
  spec's Roadmap follow-ups.
* **An rdflib `Store` plugin.** rdflib's plugin protocol is large and its triple-at-a-time
  model is slow over FFI. This is Phase 2 at the earliest (open question 2).
* **Free-threaded CPython wheels.** abi3 does not cover the free-threaded build (3.14t).
  Phase 2 can add version-specific free-threaded wheels.
* **Windows wheels in Phase 1.** Sparkles builds and tests on Linux and macOS only (the
  flake's systems). Windows waits until the engine is tested there.
* **PyPy.** PyO3 supports PyPy 3.11, but Phase 1 builds and tests CPython only.
* **Publishing to PyPI.** Phase 1 builds wheels locally and in the flake. Publishing,
  signing and a release workflow are Phase 2.

## 2. Crate, package and build

### 2.1 Layout

```
crates/sparkles-py/
  Cargo.toml        the cdylib crate, its own workspace and Cargo.lock
  pyproject.toml    maturin build backend, project metadata
  src/              the Rust module `sparkles._sparkles`
  python/sparkles/  __init__.py, _errors.py, the .pyi stubs and py.typed
  tests/            the pytest suite
```

The compiled module is `sparkles._sparkles`. `sparkles/__init__.py` re-exports its
classes and functions, and defines the exception hierarchy in pure Python (§5), which is
the simplest way to give an exception two built-in bases. The distribution name is
`sparkles-rdf`, because a short name like `sparkles` is likely taken on PyPI. The import
name is `sparkles`.

### 2.2 Keeping the crate out of the default workspace

The crate is listed in the root workspace's `exclude` and declares its own `[workspace]`.
It has its own `Cargo.lock`, which starts as a copy of the root lock so that both resolve
the same versions, and it repeats the root's `[patch.crates-io]` entry for the vendored
spargebra and the root's profiles.

The alternative was a workspace member left out of `default-members`. It was rejected for
three reasons:

* `mise run lint` and `mise run test` use `--workspace`, so every developer and every CI
  run would compile PyO3 and the bindings, whether or not they touch Python.
* A test or doctest target of a PyO3 crate links against libpython. `cargo test
  --workspace` would then need a Python installation with its shared library, which the
  Rust build does not need today.
* maturin and PyO3 choose link arguments from the `PYO3_BUILD_EXTENSION_MODULE`
  environment variable, which `cargo` alone does not set. A member crate would build
  differently under `cargo build` and under maturin.

The cost is a second lock file. The `py:lock` task (§8) refreshes it from the root lock,
and the flake check fails when it no longer matches the crate's dependencies. The crate
uses path dependencies on `crates/sparkles` and the other library crates, which keep
inheriting their dependency versions from the root workspace.

### 2.3 Cargo features

The crate's features have the server's names, so a build can be configured the same way:

| Feature | Default | Effect |
|---|---|---|
| `reasoning` | on | `Dataset.reason`, `Dataset.clear_inferences` (crate `sparkles-reasoner`) |
| `shacl` | on | `Dataset.validate_shacl` (crate `sparkles-shacl`) |
| `shex` | on | `Dataset.validate_shex` (crate `sparkles-shex`) |
| `text` | on | `sparkles/text`, so `text:query` works on datasets with a text index |
| `geo` | on | `sparkles/geo`, the GeoSPARQL functions |
| `mimalloc` | on | mimalloc as the allocator of the extension's own allocations |

`sparkles/zstd` and `sparkles/brotli` are always on, as in the server, so compressed
inputs and dumps work with every codec. In a build without a feature, its methods still
exist, and they raise `UnsupportedError` that names the missing feature. The stubs then
stay valid for every build, and `sparkles.FEATURES` lists what the build has.

### 2.4 Wheels

* **ABI.** PyO3's `abi3-py310` feature. CPython 3.9 reached end of life in October 2025,
  which makes 3.10 the oldest supported release in Phase 1. `requires-python` is
  `>=3.10`.
* **Platforms.** manylinux 2.28 on x86_64 and aarch64, and macOS 11 or later on x86_64
  and arm64. maturin checks the manylinux policy with auditwheel rules. The flake check
  builds the wheel for the host platform only.
* **Build backend.** maturin 1.x, declared in `pyproject.toml` (PEP 517). `pip install
  crates/sparkles-py` builds from source with a Rust toolchain.
* **Licenses.** The wheel carries the Apache-2.0 license of Sparkles and a generated
  `THIRD_PARTY_LICENSES.md` for the crates it links, declared with `license-files`
  (PEP 639).
* **Allocator.** The extension's own allocations go to mimalloc, through the default
  `mimalloc` feature. Rust's global allocator in an extension module covers only that
  module, so the interpreter and other extensions keep their allocator. The Outcome
  records the measurement and its memory cost.

## 3. Python API

The names below are the Python API. The stubs in `python/sparkles/_sparkles.pyi` are its
reference. Parameters after `*` are keyword-only.

### 3.1 Terms

| Class | Constructor | Attributes |
|---|---|---|
| `NamedNode` | `NamedNode(value: str)` | `value` |
| `BlankNode` | `BlankNode(value: str \| None = None)` | `value` |
| `Literal` | `Literal(value, *, datatype=None, language=None, direction=None)` | `value`, `datatype`, `language`, `direction` |
| `Triple` | `Triple(subject, predicate, object)` | `subject`, `predicate`, `object` |
| `Quad` | `Quad(subject, predicate, object, graph_name=None)` | `subject`, `predicate`, `object`, `graph_name`, `triple` |
| `DefaultGraph` | `DefaultGraph()` | none |
| `Variable` | `Variable(value: str)` | `value` |

All term classes are immutable, hashable and compare by RDF term equality. `str(term)`
gives the N-Triples form, such as `<http://ex.org/a>` or `"42"^^<…#integer>`, and
`repr(term)` gives a constructor call. `Triple` and `Quad` unpack like tuples, so
`s, p, o = triple` works.

* `NamedNode` validates its IRI and raises `ValueError` on an invalid one.
* `BlankNode()` without a value gets a fresh random label. §3.5 explains how labels map
  to stored blank nodes.
* `Literal(value)` with a `str` value is a plain string literal, with `language` a
  language-tagged string, and with `datatype` a typed literal. `direction` (`"ltr"` or
  `"rtl"`) makes an RDF 1.2 directional language-tagged string and requires `language`.
  A non-string `value` is converted by its Python type (§4.2), and then `datatype` and
  `language` must be omitted.
* `Literal.to_python()` returns the native Python value for the XSD datatypes of §4.2
  and the lexical form otherwise.
* `Triple` is also an RDF 1.2 triple term and may be the object of another triple.
* `Quad`'s `graph_name` defaults to `DefaultGraph()`.

### 3.2 Datasets

```python
class Dataset:
    def __init__(self, path: str | os.PathLike | None = None, *,
                 union_default_graph: bool = False) -> None: ...
    @staticmethod
    def memory() -> Dataset: ...
    @staticmethod
    def open(path: str | os.PathLike, *, union_default_graph: bool = False) -> Dataset: ...
    def close(self) -> None: ...
    def __enter__(self) -> Dataset: ...
    def __exit__(self, *exc) -> None: ...
    path: str | None                  # None for an in-memory dataset
```

`Dataset()` is in memory and `Dataset(path)` opens or creates a persistent database
directory, which stays locked while the dataset is open. `close()` releases this handle.
The directory's lock is released once the iterators and transactions that still use the
dataset are gone. A closed dataset raises `InvalidInputError` on every method. The
dataset is a context manager that closes on exit.

### 3.3 Loading

```python
def load(self, input: str | bytes | IO[bytes] | IO[str] | None = None,
         format: RdfFormat | str | None = None, *, path: str | os.PathLike | None = None,
         base_iri: str | None = None, to_graph: NamedNode | str | None = None,
         compression: str | None = None, lenient: bool = False) -> int: ...
def load_files(self, paths: Iterable[str | os.PathLike], *,
               to_graph: NamedNode | str | None = None) -> int: ...
```

`load` reads RDF from `input` or from the file at `path` and returns the number of new
quads. `format` is required for `input`. For a path it defaults to the format of the file
name, so `data.ttl.gz` is gzipped Turtle. Formats are Turtle, N-Triples, N-Quads, TriG,
N3, RDF/XML and JSON-LD. Compressed data (gzip, zstd, brotli, LZ4) is recognized by its
magic bytes, then by the file extension, as in `sparkles load`. `compression` forces a
codec. `to_graph` puts the triples of a triple format into a named graph, `lenient`
skips the validation of IRIs and language tags, and `base_iri` resolves relative IRIs.
`load_files` loads many files in one commit through the parallel bulk path.

### 3.4 SPARQL

```python
def query(self, query: str, *, base_iri=None, prefixes: Mapping[str, str] | None = None,
          bindings: Mapping[str | Variable, Term] | None = None,
          default_graph: Iterable[NamedNode | str] | None = None,
          named_graphs: Iterable[NamedNode | str] | None = None,
          include_inferred: bool = False, timeout: float | None = None
          ) -> QuerySolutions | bool | QueryTriples: ...
def select(self, query: str, **options) -> QuerySolutions: ...
def ask(self, query: str, **options) -> bool: ...
def construct(self, query: str, **options) -> QueryTriples: ...
def update(self, update: str, *, base_iri=None, prefixes=None) -> UpdateStats: ...
```

`query` returns a `QuerySolutions` for SELECT, a `bool` for ASK, and a `QueryTriples` for
CONSTRUCT and DESCRIBE. `select`, `ask` and `construct` check the query form and raise
`InvalidInputError` on another one, which lets type checkers see the result type.

* `bindings` pre-binds variables, like `QueryOptions::initial_bindings`.
* `default_graph` and `named_graphs` replace the query's dataset, like the protocol's
  `default-graph-uri` and `named-graph-uri`.
* `include_inferred` merges the reasoner's `urn:x-sparkles:inferred` graph into the
  default graph, as the server does for reasoning datasets.
* `prefixes` declares prefixes for the query text, and `timeout` is in seconds.
* `update` runs a SPARQL Update request in one transaction and returns `UpdateStats`,
  whose `inserted` and `deleted` count quads.

`QuerySolutions` is an iterator of `QuerySolution` and has `variables`, a list of
`Variable`. A `QuerySolution` behaves like a tuple of terms and also maps names to terms:

* `solution[0]`, `solution["name"]` and `solution[Variable("name")]` return the term or
  `None` when the variable is unbound;
* `tuple(solution)` and iteration give the values in `variables` order;
* `solution.as_dict()` returns a `dict` of the bound variables;
* `len(solution)` is the number of variables.

`QueryTriples` is an iterator of `Triple`.

### 3.5 Quads

```python
def add(self, quad: Quad) -> bool: ...
def remove(self, quad: Quad) -> bool: ...
def extend(self, quads: Iterable[Quad | Triple]) -> int: ...
def quads_for_pattern(self, subject=None, predicate=None, object=None,
                      graph_name=None) -> QuadIterator: ...
def __iter__(self) -> QuadIterator: ...
def __contains__(self, quad: Quad) -> bool: ...
def __len__(self) -> int: ...
def named_graphs(self) -> list[NamedNode | BlankNode]: ...
def clear_graph(self, graph_name: NamedNode | DefaultGraph | str) -> int: ...
def clear(self) -> None: ...
```

A `None` pattern position matches anything. `graph_name=None` matches every graph,
including the default graph, and `DefaultGraph()` matches the default graph only, as in
pyoxigraph. `add`, `remove` and `extend` commit at once. `extend` writes all its quads in
one commit, and a `Triple` in it goes to the default graph.

Blank nodes follow the Rust API. A blank node read from the dataset has a label of the
form `b<hex>` that names the stored node, so it can be used in a later pattern, removal
or binding. Any other label names a new node, and the same label within one `extend` or
transaction names the same node. Two separate `add` calls with `BlankNode("x")` create two
nodes. pyoxigraph keeps labels across writes, and this difference is documented in the
usage guide.

### 3.6 Transactions

```python
with ds.transaction() as tx:
    tx.add(quad)
    tx.remove(other)
    tx.extend(quads)
    found = tx.quads_for_pattern(None, knows, None)   # sees the transaction's changes
```

`transaction()` takes the dataset's single writer lock and returns a `Transaction`. The
block commits when it ends normally and rolls back when it raises. `tx.commit()` and
`tx.rollback()` end it explicitly, and a transaction that is garbage-collected without
either rolls back. `quads_for_pattern` and `__contains__` on the transaction see its own
uncommitted changes. Queries on the dataset during the transaction read the last commit.

A write on the dataset from the thread that holds an open transaction would wait for its
own lock forever. The binding detects this and raises `ConflictError` instead. Writes
from other threads wait until the transaction ends, without holding the GIL.

### 3.7 Output and maintenance

```python
def dump(self, output: str | os.PathLike | IO[bytes] | None = None,
         format: RdfFormat | str | None = None, *,
         from_graph: NamedNode | DefaultGraph | str | None = None,
         compression: str | None = None) -> bytes | None: ...
def compact(self) -> None: ...
def backup(self, directory: str | os.PathLike) -> str: ...
prefixes: dict[str, str]
def set_prefix(self, prefix: str, iri: str) -> None: ...
```

`dump` serializes the dataset. It returns `bytes` when `output` is `None`, writes a file
when `output` is a path, and writes to a binary file object otherwise. A quad format
writes every graph, and a triple format writes the default graph, or `from_graph`. A path
takes its format and compression from its name, so `out.nq.zst` writes zstd-compressed
N-Quads. `compression` overrides it. `compact()` merges the pending changes into a new
index generation, like `sparkles compact`. `backup()` writes a compressed N-Quads backup
into a directory and returns its path.

The module also has `parse(input=None, format=None, *, path=None, base_iri=None,
lenient=False)`, which returns an iterator of `Quad` without a dataset, and
`serialize(input, output=None, format=None, *, prefixes=None)`, which writes triples or
quads. `RdfFormat` has the constants `TURTLE`, `N_TRIPLES`, `N_QUADS`, `TRIG`, `N3`,
`RDF_XML` and `JSON_LD`, the attributes `name`, `media_type`, `file_extension` and
`supports_datasets`, and the constructors `from_extension` and `from_media_type`. Every
`format` parameter also takes a name, extension or media type as a string.

### 3.8 Reasoning and validation

```python
def reason(self, profile: str = "rdfs", *, rules: str | None = None) -> ReasonReport: ...
def clear_inferences(self) -> int: ...
def validate_shacl(self, shapes: str | bytes | None = None, *, format="turtle",
                   shapes_graph: NamedNode | str | None = None,
                   data_graph: NamedNode | str | None = None,
                   include_inferred: bool = False) -> ShaclReport: ...
def validate_shex(self, schema: str, shape_map: str, *, format: str | None = None,
                  data_graph: NamedNode | str | None = None,
                  include_inferred: bool = False) -> ShexReport: ...
```

`reason` materializes the entailments of `rdfs`, `rdfs-simple` or `owl-rl`, or of Jena
rule text given as `rules`, into `urn:x-sparkles:inferred` (`sparkles.INFERRED_GRAPH`),
like `sparkles infer`. `ReasonReport` has `profile`, `rules`, `iterations`, `inferred`,
`millis` and `warnings`.

`validate_shacl` takes the shapes as text in an RDF format, or reads them from the named
graph `shapes_graph`. `ShaclReport` has `conforms` and `results`, and `to_turtle()`
returns the W3C validation report graph. Each `ShaclResult` has `focus_node`, `path`
(SPARQL property path syntax or `None`), `value`, `source_shape`,
`constraint_component`, `severity` and `message`.

`validate_shex` takes a ShExC or ShExJ schema (sniffed, or named by `format`) and a shape
map in compact or JSON syntax. Imports are resolved from files only. `ShexReport` has
`conforms`, `results` and `to_json()`. Each `ShexResult` has `node`, `shape` (an IRI
string or `"START"`), `conformant` and `reason`.

## 4. Type mapping

### 4.1 RDF terms

| RDF (oxrdf) | sparkles | pyoxigraph | rdflib |
|---|---|---|---|
| `NamedNode` | `NamedNode` | `NamedNode` | `URIRef` |
| `BlankNode` | `BlankNode` | `BlankNode` | `BNode` |
| `Literal` | `Literal` | `Literal` | `Literal` |
| `Triple` (RDF 1.2 triple term) | `Triple` | `Triple` | no equivalent |
| `GraphName::DefaultGraph` | `DefaultGraph` | `DefaultGraph` | `DATASET_DEFAULT_GRAPH_ID` |
| `Quad` | `Quad` | `Quad` | a 4-tuple |
| query variable | `Variable` | `Variable` | `Variable` |

Every parameter that takes a term also accepts the rdflib classes in the table by duck
typing, without importing rdflib. The binding recognizes `rdflib.term.URIRef`, `BNode`
and `Literal` by their class names and reads their `str` value, `datatype` and `language`.
It reads the names from the class's current MRO on every call, since a class can change
its `__module__`, `__name__` and `__bases__`, and it keeps no reference to the class. A
plain `str` skips the lookup.
A `str` is accepted where only an IRI makes sense, such as a graph name or `to_graph`.
`sparkles.rdflib` has `to_rdflib(term)` and `from_rdflib(term)` for explicit conversion,
and it imports rdflib only when called.

### 4.2 Literal values

| Python value | Literal datatype | `to_python()` returns |
|---|---|---|
| `str` | `xsd:string` | `str` |
| `bool` | `xsd:boolean` | `bool` |
| `int` | `xsd:integer` | `int` (also for the derived integer types) |
| `float` | `xsd:double` | `float` (also for `xsd:float`) |
| `decimal.Decimal` | `xsd:decimal` | `Decimal` |
| `datetime.datetime` | `xsd:dateTime` | `datetime` (aware when the literal has a zone) |
| `datetime.date` | `xsd:date` | `date` |
| `datetime.time` | `xsd:time` | `time` |
| `bytes` | `xsd:base64Binary` | `bytes` (also for `xsd:hexBinary`) |

Any other datatype, and an ill-typed lexical form, gives the lexical form as `str`. The
mapping uses the lexical forms of XSD 1.1, so `Literal(1.0)` is `"1.0E0"^^xsd:double`.

## 5. Errors

The exception classes are defined in Python so that each can have two bases. The binding
maps `sparkles::Error` variants and the validators' errors onto them.

| Exception | Bases | Raised for |
|---|---|---|
| `SparklesError` | `Exception` | the root, and errors without a narrower class |
| `ParseError` | `SparklesError`, `SyntaxError` | the root of the syntax errors |
| `SparqlSyntaxError` | `ParseError` | `Error::SparqlSyntax` |
| `RdfSyntaxError` | `ParseError` | `Error::RdfParse`, invalid rules, shapes and ShEx schemas |
| `InvalidInputError` | `SparklesError`, `ValueError` | `Error::Invalid`, a closed dataset, a wrong query form |
| `UnsupportedError` | `SparklesError`, `NotImplementedError` | `Error::Unsupported`, a feature left out of the build |
| `QueryTimeoutError` | `SparklesError`, `TimeoutError` | `Error::Timeout` |
| `CancelledError` | `SparklesError` | `Error::Cancelled` |
| `BudgetExceededError` | `SparklesError` | `Error::BudgetExceeded`, with `kind`, `limit` and `requested` |
| `StorageError` | `SparklesError`, `OSError` | `Error::Corrupt`, `Poisoned`, `StorageFull` |
| `DatasetLockedError` | `StorageError` | a database directory open in another process |
| `ConflictError` | `SparklesError` | `Error::Conflict`, `PreconditionFailed`, `WriterBusy`, a write that would deadlock on the thread's own transaction |
| `NotFoundError` | `SparklesError`, `LookupError` | `Error::NotFound` |
| `PermissionDeniedError` | `SparklesError`, `PermissionError` | `Error::NotPermitted` |
| `ServiceError` | `SparklesError` | `Error::Service` |
| `WriteRejectedError` | `SparklesError` | `Error::Rejected`, `GuardMissing` |

`Error::Io` becomes the built-in `OSError` subclass for its kind, such as
`FileNotFoundError`, as Python's own file functions raise. An invalid IRI or language tag
passed to a term constructor raises `ValueError`, and a wrong argument type raises
`TypeError`. The message of every exception is the engine's message.

## 6. Threads and the GIL

* Every call that reads or writes the store converts its arguments to Rust values with
  the GIL held, runs with the GIL released (PyO3's `Python::detach`), and converts the
  result after it takes the GIL back. That covers queries, updates, loads, dumps,
  `quads_for_pattern` batches, compaction, backups, reasoning and validation.
* `Dataset` is safe to share between threads. Reads work on snapshots and run in
  parallel. Writes go through the store's single writer lock and wait for it without the
  GIL, so a waiting writer never blocks other Python threads.
* The store's write transaction holds a lock guard that must stay on one OS thread. The
  binding runs each Python transaction on its own Rust thread, which owns the guard and
  executes the operations the Python thread sends it over a channel. The Python object
  is then free to move between threads, and the GIL is released while it waits for each
  answer.
* A dump to a Python file object writes through a buffer and takes the GIL only to call
  `write` with each full buffer.
* Ctrl-C does not interrupt a running query, because the query runs without the GIL and
  Python checks signals only in its own code. `timeout` bounds a query. Cancellation from
  Python is Phase 2 (open question 3).
* The extension module does not declare free-threading support, so a free-threaded
  interpreter loads it with the GIL enabled.

## 7. Iteration and streaming

* **SELECT.** The engine produces the whole solution table as ids, which is how it
  evaluates queries. `QuerySolutions` keeps the table and turns one row at a time into
  terms and Python objects. A large result costs 8 bytes per cell until it is consumed,
  instead of one Python object per value.
* **SELECT batches and the term cache.** `QuerySolutions` reads 1,024 rows at a time as
  ids and decodes each distinct bound id of the batch once, without the GIL. The query's
  controls are checked before a batch is read and every 64 rows while it is read. The
  result's memory budget admits the batch's ids before they are allocated, and admits
  its distinct ids and their index each time they must grow for a new id, counting the
  old and new allocations of a growth together until the old ones are freed, before the
  batch's terms are decoded. A row's cells are converted from the batch's
  decoded terms without copying them. Each `QuerySolution` that the iterator hands out
  holds the Python objects of its own cells and nothing else of its batch, so a kept
  row keeps only its own terms. The objects come from a cache of the iterator by id, so
  rows that repeat a small term share one Python object while the term stays cached.
  The cache holds at most 65,536 terms and 8 MiB of estimated term text, counting 128
  bytes for each term's object, and is cleared when either would be passed, after which
  a later row gets a new, equal object. Only the iterator holds the cache, so the cache
  is freed with the iterator even while rows are kept. A live iterator can therefore
  hold up to about 8 MiB of Python objects beyond the rows the program keeps, which is
  the memory that the shared objects cost. A term over 64 KiB is never cached. A batch
  that the iterator hands out row by row copies it once under the result's memory
  budget, the rows that bind it share that copy, and each row converts it to a Python
  object on the first read of its cell, so a large cell that the program never reads is
  never converted. The copy holds a lease on the query's memory account and not the
  query's context, so a kept row with an unread large cell keeps that copy and its
  charge but not the snapshot, query-local terms or caches of the query, and a read
  replaces the copy with the row's object. The lease moves an eager query's account to
  the shared ledger, whose charges take a lock, the first time a batch has a large term.
  A `QuerySolution` keeps 8 bytes per cell for its objects, with `None` for an unbound
  or large cell, and its large cells in a separate list that only a row with one has.
  The batches that `sparkles.rdflib` reads whole copy no large term, since it reads
  every term where the batch decoded it.
* **CONSTRUCT and DESCRIBE.** The engine returns the triples as a vector of terms.
  `QueryTriples` creates the Python objects one at a time.
* **Quad patterns.** `quads_for_pattern` picks the index permutation with the longest
  bound prefix, as `Dataset::find` does, and reads at most 4096 keys per batch. It decodes
  them as Python consumes them and starts the next batch after the last key. The
  iterator reads one snapshot, so it does not see later commits. This needs an additive
  API in `crates/sparkles`, `Dataset::quads` returning `QuadIter`, which Rust users get
  too.
* **Dumps** stream from the store to the output without building the document in memory.
* **Loads** from a Python file object read it whole first. Loads from a path stream as in
  `sparkles load`.
* **`parse`** parses the whole input before returning its iterator. A streaming parser
  is Phase 2.

## 8. Tests, tasks and CI

* **pytest suite** in `crates/sparkles-py/tests`, written from the acceptance examples
  in §10. Optional parts skip when rdflib or mypy is missing.
* **Stub check.** A test runs mypy's `stubtest` against the compiled module when mypy is
  installed, so the stubs cannot drift from the module.
* **`mise run py:build`** builds a release wheel with maturin into `target/wheels`.
* **`mise run py:test`** builds the extension with cargo in the root `target` directory,
  so it shares compiled dependencies with the workspace, assembles the package in
  `target/py`, and runs pytest on it. It uses the `python3` on `PATH` when it has pytest,
  as the dev shell's does. Otherwise it creates a virtual environment in `target/py-venv`
  with uv and installs pytest there.
* **`mise run py:lock`** refreshes `crates/sparkles-py/Cargo.lock` from the root lock.
* **Flake.** `packages.sparkles-py` builds the wheel with nixpkgs' maturin hook and
  installs it into a Python environment. `checks.python-bindings` builds it and runs the
  pytest suite on the installed package. The dev shell gets maturin, and its Python gets
  pytest, mypy and rdflib.
* **CI.** `py:test` joins `mise run ci` when it takes under a minute on a warm cache and
  needs nothing beyond the dev shell. Otherwise it stays a separate task and the flake
  check covers it (the Outcome records the choice).
* **Licenses.** `scripts/third-party-licenses.py` also writes
  `crates/sparkles-py/THIRD_PARTY_LICENSES.md` for the crates the wheel links, and
  `licenses:check` checks it.

## 9. Phasing

**Phase 1** is everything in §2 to §8.

**Phase 2** lists what is left out of Phase 1, in no particular order. The
[Outcome](#phase-2) records which items shipped.

* free-threaded (3.14t) wheels, and Windows and PyPy wheels;
* publishing to PyPI, with a release workflow that builds the manylinux and macOS wheels
  in CI;
* cancelling a running query from Python, including on `KeyboardInterrupt`;
* an rdflib `Store` plugin (open question 2);
* SPARQL results serialization from Python (`QuerySolutions.serialize` to JSON, XML, CSV
  and TSV);
* streaming `parse` and streaming loads from Python file objects;
* `update` inside a transaction;
* history and commits (`head_commit`, `commits`, point-in-time queries with `at=`),
  named snapshots and `clone_to`;
* the full-text and vector index administration (`enable_text`, vector indexes);
* write-time validation (installing the SHACL or ShEx guard from Python);
* the query builder, and `QueryOptions` budgets (`max_rows`, `max_memory_bytes`);
* pickling of terms;
* async wrappers (`asyncio.to_thread` already works, because calls release the GIL).

## 10. Acceptance examples

* **A1.** `Dataset()` is empty. After `ds.load(b"<a:s> <a:p> \"x\" .", "nt")`,
  `len(ds) == 1` and `Quad(NamedNode("a:s"), NamedNode("a:p"), Literal("x")) in ds`.
* **A2.** `ds.load(path="data.ttl.gz")` loads the same quads as the uncompressed file,
  and `ds.load(gzip.compress(text), "turtle")` does too.
* **A3.** A persistent dataset written, closed and reopened has the same quads. Opening
  the same directory twice in the same process raises `DatasetLockedError`, and closing
  the first opens the way for the second.
* **A4.** `ds.query("SELECT ?s ?o WHERE { ?s ?p ?o } ORDER BY ?o")` iterates
  `QuerySolution`s where `sol["o"]`, `sol[1]` and `sol[Variable("o")]` are the same
  `Literal`, `tuple(sol)` has two terms, and an unbound OPTIONAL variable is `None`.
* **A5.** `ds.query("ASK { ?s ?p ?o }") is True`. A CONSTRUCT query returns `Triple`s,
  and `ds.select("ASK {}")` raises `InvalidInputError`.
* **A6.** `ds.query("SELECT * WHERE {")` raises `SparqlSyntaxError`, which is also a
  `SyntaxError` and a `SparklesError`. Loading malformed Turtle raises `RdfSyntaxError`,
  and loading a missing path raises `FileNotFoundError`.
* **A7.** `ds.update("INSERT DATA { <a:s> <a:q> 1 }").inserted == 1`, and
  `bindings={"s": NamedNode("a:s")}` restricts a query to that subject.
* **A8.** In `with ds.transaction() as tx:`, a quad added is visible to
  `tx.quads_for_pattern` and not to `ds.query` until the block ends. An exception in the
  block discards the changes. `ds.add` inside the block raises `ConflictError`.
* **A9.** A literal round-trips for every Python type of §4.2, and `Literal("chat",
  language="fr")`, a directional literal and a triple term round-trip through a dataset.
* **A10.** `ds.dump(format="nq")` returns bytes that load into a new dataset with the
  same quads, and `ds.dump(path / "out.nq.zst")` writes zstd that loads back.
* **A11.** With the default features, `ds.reason("rdfs")` makes `?x a :Animal` match a
  `:Dog` instance when `include_inferred=True`. `validate_shacl` reports a `sh:minCount`
  violation with its focus node and path, and `validate_shex` reports a nonconformant
  node.
* **A12.** While one thread runs a long query, another Python thread keeps running, and
  queries from four threads on one dataset all succeed.
* **A13.** `quads_for_pattern` over 10,000 matching quads yields them all in index order,
  and an iterator taken before a commit does not see it.
* **A14.** mypy's `stubtest sparkles` passes, and an rdflib `URIRef` passed as a subject
  matches like the equal `NamedNode`.

## 11. Open questions

1. **Distribution name.** `sparkles-rdf` is a placeholder until a PyPI name is chosen.
   Default: `sparkles-rdf`, import name `sparkles`.
2. **rdflib integration depth.** A `Store` plugin would let `rdflib.Graph(store="sparkles")`
   run SPARQL in Sparkles. Default: term conversion only in Phase 1, and the plugin after
   a measurement of its per-triple overhead.
3. **Interrupting queries.** Running the query on a worker thread while the calling
   thread polls `PyErr_CheckSignals` would make Ctrl-C work, at the cost of a thread
   hop per query. Default: Phase 2, with the hop only for queries that pass
   `interruptible=True`.
4. **Blank node labels across writes.** pyoxigraph keeps a label's identity across
   writes. Sparkles could keep a per-dataset label table in the binding, but it would grow
   without bound. Default: follow the Rust API and document it.

## 12. Sources

* PyO3 0.29 user guide and API docs: classes, `Python::detach`, `abi3` features, building
  and distribution, and `PYO3_BUILD_EXTENSION_MODULE`.
* maturin 1.x user guide: mixed Rust and Python projects, `python-source`,
  `module-name`, `pyproject.toml` metadata and manylinux compliance.
* PEP 384 (stable ABI), PEP 517 (build backends), PEP 561 (typed packages), PEP 599 and
  PEP 600 (manylinux), PEP 639 (license files), and the Python release schedule for end
  of life dates.
* pyoxigraph's documentation (MIT OR Apache-2.0): the `Store`, term, `parse`,
  `serialize` and `RdfFormat` API, read for names and signatures.
* rdflib's documentation (BSD-3-Clause): `rdflib.term` and `Literal.toPython`, read for
  the term model and the native value mapping.
* mypy's `stubtest` documentation.
* Sparkles code: `dataset.rs`, `sparql/mod.rs`, `io.rs`, `codec.rs`, `error.rs`,
  `store.rs` (`WriteTxn`, scans), and the entry points of the reasoner, SHACL and ShEx
  crates.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`P01-python-bindings.md`](P01-python-bindings.md), written on 2026-10-02
  independently from:
  - the Sparkles code;
  - the PyO3 0.29 user guide and API documentation, and the maturin 1.x user guide;
  - PEPs 384, 517, 561, 599, 600 and 639, and the CPython release schedule;
  - pyoxigraph's documentation (MIT OR Apache-2.0), read for the names and signatures of
    its store, term, `parse`, `serialize` and `RdfFormat` API;
  - rdflib's documentation (BSD-3-Clause), read for `rdflib.term` and
    `Literal.toPython`.
- **Implementation, Phase 1** (2026-10-02): from the spec and the Sparkles code. No code
  was copied from pyoxigraph or rdflib.
  - `crates/sparkles-py` is a cdylib crate in its own cargo workspace. The term classes,
    result iterators, transactions and error mapping are written against PyO3's class and
    function macros. The Python exceptions are defined in `sparkles/_errors.py`.
  - Transactions run the engine's closure-based `Dataset::transaction` on a worker
    thread, which owns the writer lock's guard, and receive operations over a channel.
  - `Dataset::quads` and `QuadIter` were added to `crates/sparkles` for the streaming
    `quads_for_pattern`. They read the index in batches with the existing
    `Snapshot::scan_between`.
  - **Dependencies:** `pyo3` 0.29.3 (MIT OR Apache-2.0) with the `abi3-py310` feature,
    with `pyo3-ffi`, `pyo3-macros` and `pyo3-macros-backend` 0.29.3 (MIT OR Apache-2.0)
    linked or expanded into the extension, and `pyo3-build-config` 0.29.3 (MIT OR
    Apache-2.0), `target-lexicon` 0.13.5 (Apache-2.0 WITH LLVM-exception) and `heck`
    0.5.0 (MIT OR Apache-2.0) at build time only. None of them is linked into the
    `sparkles` binary. `crates/sparkles-py/THIRD_PARTY_LICENSES.md` lists the crates the
    wheel links.
  - **Build and test tools, not shipped:** maturin 1.15.0 (MIT OR Apache-2.0), pinned in
    `mise.toml` for `py:build` and taken from nixpkgs in the flake; pytest (MIT), mypy and
    its `stubtest` (MIT) and rdflib (BSD-3-Clause) for the test suite, from the dev shell
    or nixpkgs.
- **Rejected** (spec §2.2 and §11):
  - a workspace member left out of `default-members`, which would make every workspace
    lint and test build compile PyO3;
  - an rdflib `Store` plugin in Phase 1;
  - a binding-side table that keeps blank-node labels across writes;
  - holding the store's write transaction in the Python object, which needs its guard on
    one thread.

## Outcome

The synchronous and async APIs cover queries, cursors, transactions, bulk I/O and
administration. [Async datasets and cursors](#async-datasets-and-cursors) describes
their scope. Reusable plans, per-call overhead and memory work remain under items
32, 33 and 40. Item 58 still requires public registry evidence.

**Delivered.** Phase 1 landed on 2026-10-02 (`fa56e12`) as specified in §2 to §8:

* `crates/sparkles-py`, a cdylib crate in its own cargo workspace, excluded from the root
  workspace for the reasons of §2.2, with its own `Cargo.lock`, the spargebra patch and
  the root's profiles;
* the `sparkles` package, with the API of §3, the type mapping of §4, the exception
  hierarchy of §5 in `sparkles/_errors.py`, `.pyi` stubs, `py.typed` and
  `sparkles.rdflib`;
* `Dataset::quads` and `QuadIter` in `crates/sparkles` (`70aa0c9`), the additive API for
  the streaming `quads_for_pattern` of §7. They read 4096 keys per batch with
  `Snapshot::scan_between`, and a Rust test compares them with `Dataset::find` across
  batches, before and after compaction;
* transactions on a worker thread that owns the writer lock's guard (§6), with the
  `ConflictError` guard for writes from the transaction's own thread;
* the cargo features `reasoning`, `shacl`, `shex`, `text` and `geo`, all on by default,
  with zstd and brotli always on;
* `mise run py:build`, `py:test`, `py:lint` and `py:lock`, the flake's
  `packages.sparkles-py` and `checks.python-bindings`, and maturin, pytest, mypy and
  rdflib in the dev shell;
* `crates/sparkles-py/THIRD_PARTY_LICENSES.md`, written by
  `scripts/third-party-licenses.py` and shipped in the wheel with the project's license.

**Deviations and decisions.**

* `py:test` and `py:lint` are part of `mise run ci`. The first run compiles the
  extension and the engine with the Python crate's settings, about 4.5 minutes on the
  development machine once the workspace's dependencies are built. Later runs rebuild in
  seconds, and the 56 tests take 7 to 12 seconds on an idle machine. The tests are
  deterministic. The one timing-sensitive assertion, that another thread runs during a
  query, applies only when the query takes over 50 ms.
* `py:test`, `py:lint` and `mise run licenses` let cargo add a new dependency of the
  library crates to the crate's lock, as cargo does with the root lock. A dependency
  added elsewhere then needs only `mise run licenses`, which it needs for the root lock
  anyway. `py:build`, `licenses:check` and the flake check use the lock as committed.
* `Literal` from a `float` uses Python's `repr`, such as `"1.5"^^xsd:double`, with `INF`,
  `-INF` and `NaN` for the special values. §4.2 asked for the canonical form `1.0E0`.
  Both are valid lexical forms of `xsd:double`, and the value round-trips.
* Terms pickle. `Literal` pickles through a private constructor, `_literal`, which the
  stubs leave out. §9 listed pickling for Phase 2.
* `validate_shacl` takes `format=None`, which means Turtle, rather than
  `format="turtle"`. The parameter takes the same values as every other `format`.
* Predicates must be `NamedNode` or an rdflib `URIRef`. A plain `str` is accepted only
  where §4.1 allows it, for graph names, `to_graph` and the query's graph lists.
* `Transaction.quads_for_pattern` returns a list, because the transaction's own view is
  read in one request to its worker thread.
* `QuerySolution` also has `get`, `keys` and `in` (a bound variable), and `Dataset` has
  `closed`.
* A database directory that is already open, in this process or another, raises
  `DatasetLockedError`. The binding recognizes it by the store's message, because the
  engine reports it as `Error::Invalid`.
* The wheels are tagged for the machine that builds them. `py:build` on the development
  machine writes `cp310-abi3-manylinux_2_38_x86_64`, from the host's glibc, and the
  flake's maturin hook writes `cp310-abi3-linux_x86_64` without a manylinux check. The
  manylinux 2.28 and macOS wheels of §2.4 need builds on those images, which is Phase 2
  with the release workflow.
* The module declares that it needs the GIL (`gil_used = true`), as §6 says. PyO3 0.28
  made free-threading support the default for modules.

**Test results at landing.** All 56 tests pass in `mise run py:test` with CPython 3.14
and in the flake check on the installed wheel. They include mypy's `stubtest` against
the compiled module and the rdflib tests. The extension also loads and runs in CPython
3.11. nixpkgs no longer has CPython 3.10, so the abi3-py310 floor was compiled against
but not run. `cargo clippy` passes on the crate with its default features and with none,
and `cargo test -p sparkles` covers the new `Dataset::quads`.

**Measurements.** The release wheel is 10.5 MB, and its extension module, with its
symbols stripped, is 25 MB unpacked. `py:build` takes 4.5 minutes from a cold release
build of the crate, with thin LTO.

**Not built in Phase 1.** Everything in the Phase 2 list of §9 except pickling.

### Phase 2

**Delivered.** Phase 2 landed on 2026-10-02. It built these items of §9:

* **An rdflib `Store` plugin.** `sparkles.rdflib.SparklesStore` is registered with an
  `rdflib.plugins.store` entry point as `Sparkles`. It is context-, formula- and
  graph-aware and serves `Graph`, `ConjunctiveGraph` and `Dataset`. SPARQL queries, with
  `initNs` and `initBindings`, and updates of the default graph run in Sparkles' engine.
  Prepared queries, updates with `initBindings` and updates of other graphs raise
  `NotImplementedError`, so rdflib evaluates them itself over the store.
* **A release workflow.** `.github/workflows/python-wheels.yml` builds abi3 wheels for
  manylinux 2.28 and musllinux 1.2 on x86_64 and aarch64, macOS x86_64 and arm64, and
  Windows x64, and an sdist, and tests each installation. Its publish job uses PyPI
  trusted publishing and runs only for a `py-v*` tag when the repository variable
  `PYPI_PUBLISH` is `true`, so nothing is published as committed.
* **Cancellation.** Ctrl-C raises `KeyboardInterrupt` and stops a running query or
  update. A `CancelToken` cancels from any thread.
* **Results serialization.** `QuerySolutions.serialize` writes JSON, XML, CSV or TSV, and
  `QueryTriples.serialize` writes any RDF format.
* **Streaming.** `parse` parses as it reads, and `Dataset.load` streams a file object
  into one transaction.
* **`update` inside a transaction**, and `query` there too, both seeing the
  transaction's changes.
* **History.** `head_commit`, `commits`, `at=` on the query methods, named snapshots,
  `history`, `set_retention` and `clone_to`.
* **The text and vector index administration**, and **write-time validation** with
  SHACL or ShEx guards, configured with dicts in the engine's JSON shape.
* **The query builder** (`sparkles.querybuilder`) and the budgets `max_rows`,
  `max_memory_bytes` and `max_rows_produced`.

The engine gained additive APIs for them: `Transaction::insert_linked`, `blank_node`,
`query_with` and `update_with`, `sparql::update::update_in`, `WriteTxn::bnode_allocated`,
`Dataset::quads_by_triple` and `Codec::reader_send`.

**Deviations and decisions.**

* Every query and update from Python's main thread runs on a long-lived helper thread
  while the main thread waits without the GIL and runs signal handlers every 20 ms.
  Open question 3 proposed the hop only with `interruptible=True`. A thread spawned per
  request cost about 30 µs, so the binding keeps one helper thread instead. A small ASK
  query then takes about 20 µs from the main thread and 14 µs from another thread, where
  the request runs in place because Python handles signals only on its main thread.
  Ctrl-C therefore works without an option. A query in a transaction is interrupted the
  same way. The round of 2026-10-10 below runs `Dataset.query` in place on the main
  thread instead, with a signal wakeup socket in place of the helper thread.
* A blank node label that Sparkles hands out (`b…`) now names its stored node in writes
  too, through `Transaction::insert_linked`. Phase 1 made a new node for it on insert,
  which left no way to add a triple to an existing blank node from Python.
* An update in a transaction that fails after it began to change data aborts the
  transaction, since the engine has no savepoints. A syntax error does not.
* The rdflib store maps contexts named by blank nodes to IRIs under
  `urn:x-sparkles:rdflib:graph:` so that SPARQL can name them, and N3 formulae and
  variables to IRIs under `urn:x-sparkles:rdflib:formula:` and `variable:`. It keeps a
  table from rdflib blank node labels to stored nodes for the store's lifetime, the
  label table that open question 4 avoided for `Dataset`. It gathers writes and commits
  them before the next read, so a parse costs one commit. It refuses relative IRIs,
  which rdflib accepts.
* Empty graphs added through rdflib's `Dataset.graph()` are listed until the store
  closes, because Sparkles keeps no empty graphs.
* `maturin sdist` leaves out the vendored spargebra that `[patch.crates-io]` names, so
  `scripts/py-sdist.py` adds it. The workflow and `mise run py:sdist` use the script.
* Opening a database directory installs the write-time validation of its
  `validation.json`, as the server does. Phase 1 left it out, so such a database refused
  every write from Python.
* The stub test now passes an allowlist to stubtest instead of
  `--ignore-missing-stub`, so a runtime name without a stub fails it.

**Test results at landing.** The suite has 140 tests. They pass in `mise run py:test`
with CPython 3.14, where the entry point test skips because the test build is not
installed, and in `mise run ci`. A manylinux 2.28 wheel built in the `quay.io/pypa` image passed it on
CPython 3.10 and 3.14, and a musllinux 1.2 wheel built from the sdist passed it in
Alpine, where requests run slower and the cancellation tests no longer bound the time a
cancelled query takes to stop. rdflib's own store tests from its repository, `test_graph_context.py`,
`test_graph_formula.py` and `test_dataset.py`, run the plugin through 16 tests and pass
once their relative IRIs are made absolute. `tests/test_rdflib_store.py` follows their
scenarios.

**Measurements.** On 100,000 triples and against rdflib's in-memory store on the same
machine, a parse into the plugin takes about as long, iterating every triple takes
about four times as long, `g.value` lookups about three times, and a SPARQL join with
grouping is 40 to 80 times faster.

Phase 2 left publication, PyPy and free-threaded wheels and async wrappers for
later work. At that point only the workflow built macOS, Windows and aarch64 wheels.

### Later additions

Other features added methods to the bindings after Phase 2, on 2026-10-02.
`validate_shacl` reads shapes in the SHACL Compact Syntax with `format="shaclc"`
([G03](G03-shaclc.md#outcome)). `QueryTriples` gained a `quads` attribute for CONSTRUCT
templates with `GRAPH` ([G06](G06-arq-query-extensions.md#outcome)), and dataset queries
use the dataset's DESCRIBE setting. `Dataset.embed` and `reembed_vector_index` serve the
embeddings of [F08](F08-embeddings-on-write.md), and `Dataset.apply_patch` applies an RDF
Patch as one commit and returns its `PatchStats` ([F10](F10-replication.md)).

On 2026-10-03 the bindings took the rest of the engine's syntaxes
and inputs:

* `RdfFormat` names Jena's TriX, RDF Thrift, RDF Protobuf and RDF/JSON, and `load`,
  `load_files`, `dump`, `parse`, `serialize` and `QueryTriples.serialize` read and write
  them. Their reader and writer moved from the server crate into the core crate as
  `sparkles::jena_formats`. An input in one of them was converted to N-Quads in memory
  before it was parsed. It streams since a later change, described below.
* `Dataset.load` reads CSV and TSV tables with the mapping of spec
  [C05](C05-tabular-imports.md), through `mapping`, `template`, `key` and `base_iri`.
* The query methods of datasets and transactions take `describe`, a DESCRIBE mode or a
  dict of options over the dataset's setting. A transaction now uses the dataset's
  setting, where it used the defaults before.

`tests/test_formats_tables_describe.py` covers the three, and the stub test checks the
new names and arguments.

A later change made the inputs in Jena's syntaxes stream. The engine's reader runs on a
thread of its own and writes N-Quads to a pipe. `parse` and a file object's `load` parse
them from the pipe as they arrive, so the first quads come before the input has been
read and a syntax error ends the iteration. `load` from a path or from bytes, and
`load_files`, keep the bulk loader. The reader writes the N-Quads to a temporary file in
the system's temporary directory, which the loader reads and the binding removes when
the load ends. TriX, RDF Thrift and RDF Protobuf stream, and RDF/JSON's reader reads its
whole document first. Bytes given as input are copied once, as for the other syntaxes.
A parse of 400,000 quads from an RDF Thrift file (34 MB as N-Quads) raised the process's
peak memory by 3 MiB, where the earlier conversion held the input and all of its
N-Quads. The tests check that a file object streams in each binary syntax and TriX, that
a truncated stream fails as a syntax error, and, in a child process with its own
`TMPDIR`, that parsing a large RDF Thrift file grows the peak memory by less than a
quarter of the N-Quads' size and that a load removes its temporary file.

### Names after P06

[P06](P06-library-admin-api.md#phase-2-native-python-handles) Phase 2 moved the
administration methods named above onto property handles of `Dataset` and removed the
flat names. The query, load, dump, transaction and term APIs are unchanged, and
`head_commit`, `clone_to`, `compact`, `embed` and `apply_patch` stay on `Dataset`.

| Name in this spec | Current name |
|---|---|
| `reason(profile, rules=…)` | `ds.reasoning.run(profile, rules=…)` |
| `validate_shacl(…)` | `ds.validation.shacl(…)` |
| `validate_shex(…)` | `ds.validation.shex(…)` |
| `write_validation()`, `set_write_validation(config)` | `ds.validation.guard.get()`, `.set(config)`, `.reset()` |
| `commits(…)` | `ds.history.commits(…)` |
| `create_snapshot(name)` and the other snapshot methods | `ds.snapshots.create(name)`, `.list()`, `.delete(name)` |
| `set_retention(…)` | `ds.settings.retention.set(…)` |
| `enable_text(config)`, `text_status()` | `ds.indexes.text.enable(config)`, `.status()` |
| the vector index methods, `reembed_vector_index(name)` | `ds.indexes.vector`, `ds.indexes.vector.reembed(name)` |

Reports that the flat methods returned with snake_case keys are camelCase dictionaries
now, such as `sourceQuads` in the report of `clone_to`. `ds.validation.guard.reset()`
returns `None`, where `set_write_validation(None)` returned a status dictionary.

**Release platforms (2026-10-09).** The release workflows now build only for Linux on
x86_64 and arm64 and for macOS on Apple silicon, on Namespace runners. The Windows and
Intel macOS jobs were removed to keep CI time down. The code paths for those platforms
remain, and they come back by adding their jobs again.

**Fine-grained calls (2026-10-09).** The binding comparison of `mise run
bench:bindings` measured the rdflib plugin at 105,000 triples against rdflib's Memory
store. Iteration, pattern lookups, `contains` and `Graph.value` were 1.7 to 2.6 times
slower, while queries were far faster. Four changes followed.

* The quad and solution iterators hand out an item they have already decoded without
  giving up the GIL. Only a refill, which reads the store, runs without it.
* A native helper, `sparkles._RdflibNodes`, turns a whole batch of quads or SELECT rows
  into tuples of rdflib nodes and keeps the node of each IRI and literal it has seen.
  Blank nodes and the plugin's own `urn:x-sparkles:rdflib:` IRIs still go through the
  plugin's Python conversion every time, because their rdflib form depends on the
  store's state. A transaction gives the helper its matches through
  `Transaction._quads_iter`.
* The plugin keeps the `NamedNode` of each `URIRef` used in a pattern and the graph of
  each plain `Graph` context it reads. Writes do not fill the IRI cache.
* Listing the named graphs counted every quad of every graph held in the store's delta,
  which made each SPARQL query through the plugin cost about 0.5 ms more on a store
  filled through rdflib. The engine now stops at the first quad of each graph.

In an A/B/B/A comparison on a busy laptop, with rdflib's Memory store in brackets,
iterating every triple went from 179 to 95 ms [82], `(s ? ?)` for 1,000 subjects from
20 to 10 ms [9.4], 1,000 `contains` probes from 6.4 to 3.7 ms [1.5], 1,000
`Graph.value` lookups from 8.5 to 4.6 ms [3.1], and a small SELECT through
`Graph.query` from 0.67 to about 0.11 ms. Adds were unchanged. These figures are
directional, and a quiet-machine run of the comparison is the authority.

**Transaction writes and pyoxigraph (2026-10-09).** A second round compared the native
API with pyoxigraph and the plugin with rdflib's Memory store again. Four changes
followed.

* A transaction's request no longer has to wake a sleeping thread in either direction.
  The caller waits for the answer by spinning for up to 20 µs without the GIL before it
  sleeps, and the transaction's thread spins for up to 50 µs for the next request. The
  caller also takes a free request channel without giving up the GIL. The spins cost up
  to 20 µs of the caller's core per slow request and up to 50 µs of one core after the
  last request of a transaction.
* On a dataset in memory, `quads_for_pattern` plans its scan and reads the first 16 quads
  with the GIL held, and `in` looks the quad up with the GIL held. Both take less time
  than giving up the GIL and taking it back. A dataset on disk keeps the detached path,
  because its reads may wait on a file.
* A scan that returns fewer quads than a batch ends there, so the iterator does not ask
  the source again.
* The rdflib plugin answers a fully bound pattern in a known graph, which is what
  `(s, p, o) in graph` asks, with one lookup. It yields the caller's own nodes, which
  equal the stored ones.

A variant that kept the Python object of each term on its `Quad`, so that a second read
of `q.subject` returned the same object, made iteration about 25% slower when each term
is read once, which is the common case. It was dropped.

The comparison ran A/B/B/A in fresh processes pinned to six cores of an 8-vCPU AMD EPYC
instance on Namespace, at 105,000 triples, with six process medians per arm. Figures
before and after are below, with pyoxigraph in brackets. A single `tx.add` went from 13
to 17 µs before to between 4 and 7 µs after [5.0], so it now ties pyoxigraph's `extend`.
Iterating every quad took 106 and 102 ms [119], `(s ? ?)` took 9.7 and 9.4 µs per subject
[9.7], `(? p o)` over 2,983 matches took 2.5 ms in both [2.9], `in` took 1.1 µs in both
[1.4], and the first object of `(s p ?)` took 1.7 µs in both [1.6]. The laptop runs that
had shown iteration 1.2 to 1.4 times slower than pyoxigraph did not reproduce on this
machine. A small SELECT with a `VALUES` block of five subjects took about 260 µs against
pyoxigraph's 126 µs, and that gap lies in query planning and evaluation, not in the
binding. Through the plugin, with the Memory store in brackets, 1,000 `contains` probes
went from 4.6 to 3.3 µs each [2.6] and `Graph.value` from 6.2 to 5.7 µs [4.7], while
`(? p o)` stayed at about 5.1 ms [3.5].

**Queries from the main thread, rdflib scans and the allocator (2026-10-09).** A third
round looked at the small `VALUES` query and the plugin's `(? p o)` pattern. Three changes
followed.

* A request made on Python's main thread runs on a helper thread so that Ctrl-C can
  cancel it (§6). Waking the helper and then waking the main thread for the answer cost
  more than the query itself on a busy machine. The helper thread now spins for up to
  50 µs for its next request before it sleeps, and the main thread spins without the GIL
  for up to 200 µs for the answer before it sleeps and polls for signals. The spins cost
  up to 200 µs of the main thread's core per request that takes longer, and up to 50 µs
  of one core after the last request of a burst.
* The rdflib plugin reads a scan as engine ids and converts each distinct id of a batch
  of 1,024 once, so the predicate and object that every row of a `(None, p, o)` pattern
  repeats cost a lookup in a small map. Before, each row decoded all three terms and
  looked each up by its text under a lock.
* The `mimalloc` feature is on by default (§2.3 and §2.4).

The comparison ran A/B/B/A in fresh processes pinned to six cores of an 8-vCPU AMD EPYC
instance on Namespace, at 105,000 triples, with four process medians per arm. The arms
are the code before the round, the round's code with the system allocator, and the
round's code with mimalloc. The small `VALUES` query went from 420 to 295 to 246 µs
[pyoxigraph 147], and the star lookup from 541 to 521 to 451 µs [288]. `addAll` went from
6.3 to 6.5 to 5.2 µs per quad [7.7], and a single `tx.add` from 6.7 to 7.0 to 6.0 µs
[6.8]. The other native cases did not change beyond the noise of the run. Through the
plugin, with rdflib's Memory store in brackets, `(? p o)` went from 6.7 to 5.1 to 4.1 ms
[4.1] and iterating every triple from 192 to 145 to 122 ms [155]. `contains` and
`Graph.value` stayed at about 4.0 and 6.7 µs [3.1 and 5.1], because each makes one
pattern call through rdflib's Python code, which the plugin does not control.

mimalloc raised the peak RSS of the benchmark process from 238 to 288 MiB with the native
API and from 207 to 240 MiB with the plugin, about 20%, against the speedups above. The
process holds 105,000 triples, and most of the increase is memory that mimalloc keeps for
reuse after the load.

The query itself takes about 65 µs in Rust on the same laptop, and planning is about
45 µs of it, while parsing takes 10 µs and evaluation 9 µs. The profile shows no single
cheap fix. Join ordering is about half of planning, and it is mostly allocation of plan
nodes and their clones. Building each scan's description text once per pattern instead
of once per index order saved nothing measurable, and it was not kept. A plan cache is
the larger fix, and the design below is for a later round in the engine.

* **Key.** The parsed query with each constant IRI and literal replaced by a numbered
  parameter, together with the options that change planning, such as the dataset clause,
  inference, the union default graph and the names of initial bindings. The rows of a
  `VALUES` block become parameters, while the number of rows stays in the key. A first
  lookup by the exact query text skips parsing as well.
* **Value.** The planned tree with parameters in place of constant ids, the table of
  variable names, and for each scan with a bound constant the order of magnitude of the
  estimate it was planned with.
* **Reuse.** A hit interns the constants of the new query, which is a vocabulary lookup
  each, and counts the prefix of each parameterized scan as the planner already does.
  The cached plan is used when every count falls in the same power-of-two bucket as
  before, and the query is planned again otherwise. A count of zero always replans,
  because the planner turns such a scan into an empty node.
* **Plan state and execution state.** Today the planner writes into the `Ctx` that
  evaluation then uses, for variable ids, terms interned from outside the store,
  registered characteristic sets, sampling and key probes. These move into an immutable
  plan state behind an `Arc`, which a cached entry shares. Each execution makes a fresh
  `Ctx` with the deadline, the budgets, the cursor owner, warnings, minted blank nodes,
  expression caches and the bound parameter values, and refers to the plan state.
* **Bounds and invalidation.** A small LRU per store, of about 256 plans of a few
  kilobytes each. The bucket check makes a plan survive commits that do not change the
  estimates much, and a compaction, which rebuilds the statistics, clears the cache.

With planning and parsing skipped, the engine's part of the small `VALUES` query would
drop from about 65 to about 15 µs.

**Queries in place on the main thread and the plugin's lookups (2026-10-10).** A fourth
round compared every binding case with pyoxigraph and the plugin with rdflib's Memory
store again. The small `VALUES` query, the star lookup and the plugin's `contains` and
`Graph.value` were behind. Three changes followed.

* `Dataset.query` on Python's main thread runs the query in place. A profile showed that
  the hop to the helper thread cost 50 to 80 µs whenever the helper had gone to sleep,
  which is the usual case for a program that makes one query at a time. While the query
  runs, the binding points `signal.set_wakeup_fd` at one end of a socket pair, and a
  watcher thread that reads the other end sets the query's cancellation flag. After the
  query the binding restores the wakeup descriptor and runs Python's signal handlers. A
  handler that raises, such as the default handler of Ctrl-C, ends the call with its
  exception. If no handler raised, a query that the signal cancelled runs again from the
  start, so a signal whose handler returns costs the work done so far. A call with a
  `CancelToken`, a call made while another wakeup descriptor is set, as asyncio does,
  and a call on a platform without Unix sockets keep the helper thread. Updates, loads
  and cursor batches also keep it.
  A query or a cursor opening on the helper thread, and a query in a transaction, also
  runs the signal handlers once more when its answer arrives, so an interrupt raised just
  before the answer comes from that call. CPython 3.14 otherwise delivers it at a later
  call or loop when the request had keyword arguments.
* A solution indexed by a variable name looks the name up first. Before, it tried to
  read the key as an integer first and threw away the failed conversion, so a lookup by
  name took 350 to 380 ns. It now takes about 120 ns.
* The rdflib plugin answers a pattern in a plain `Graph` whose subject and predicate are
  IRIs it has seen with the kept engine nodes directly, without building the pattern
  through its general conversion. A profile of `contains` had put 55% of its time in the
  plugin's own Python, 30% in rdflib's code and 15% in native calls. So the earlier
  finding that rdflib's code was the cause was only partly right.

The comparison ran A/B/B/A in fresh processes pinned to six cores of an 8-vCPU AMD EPYC
instance on Namespace, at 105,000 triples, with four process medians per arm. Figures
before and after the round are below, with pyoxigraph in brackets. The small `VALUES`
query went from 150 to 133 µs [138], the star lookup from 345 to 257 µs [285], the
employee lookup from 157 to 129 µs [136] and the two-hop `knows` query from 101 to
63 µs [56]. `MINUS`, the subquery and the grouped count went from 160, 149 and 125 µs to
110, 98 and 87 µs, against 2.2 to 5.0 ms for pyoxigraph. `in` took 1.1 µs in both [1.5],
the first object of `(s p ?)` 2.0 and 1.8 µs [1.4], `tx.add` 4.8 and 5.6 µs [5.0] and
`extend` 5.0 and 4.4 µs [5.3]. Iterating every quad took 115 and 124 ms [124]. That code
did not change, and on a laptop the two arms took 65 ms each, so the difference is the
instance's noise. On the laptop, quiet and pinned to four performance cores, with one
query per sample after a collection, the small `VALUES` query went from 118 to 68 µs
[83] and the star lookup from 265 to 126 µs [228]. The peak RSS stayed at 331 MiB
against pyoxigraph's 149 MiB.

Through the plugin, with the Memory store in brackets, `contains` went from 3.5 to
2.7 µs [2.9] and `Graph.value` from 5.4 to 4.0 µs [4.7], so both are now faster than
the Memory store. On the laptop they went from 1.68 to 1.42 µs [0.98] and from 2.58 to
2.34 µs [2.01]. The other plugin cases moved within the noise. Iterating every triple
took 110 ms [184], `(s ? ?)` 13 µs [15] and a small query about 2 ms [3.6 to 4.2].

The remaining gaps have these causes.

* The two-hop `knows` query and `Graph.value` on the native API are within 7 µs and
  0.4 µs of pyoxigraph. The first object of `(s p ?)` tied pyoxigraph in the previous
  run, so it sits at the edge of the noise.
* Each small query spends about 45 µs of the engine's 62 µs in planning and about 10 µs
  in parsing, measured in Rust on the laptop. The plan cache designed in the third round
  would remove both from a repeated query shape. Every query and call through PyO3 also
  pays about 6% for `ReferencePool::drop_deferred_references`, as pyoxigraph does.
* A small query through the plugin takes about 2 ms, against 0.14 to 0.22 ms on the
  native API, because the plugin fills the store through transactions and the data stays
  in the store's delta. The same query on the same data loaded in bulk takes the native
  API's time. Compacting 100,000 quads held in memory took 8.9 s on a busy laptop. Both
  belong to the engine's delta and compaction, not to the binding.

**Small queries over the delta and the budget test (2026-10-10).** The engine now counts
the delta's ranges in logarithmic time and keeps its predicate statistics up to date on
each write, as [C13's Outcome](C13-automatic-compaction.md#outcome) describes. On the
laptop, with 105,300 quads written through transactions, `values-star` on the native API
went from 708 to 38 µs and `star-lookup` from 675 to 73 µs, against 38 and 60 µs on the
same data loaded in bulk. Filling the store took 0.183 s against 0.187 s. The Node
binding went from 1,067 to 148 µs and from 860 to 221 µs, and the JVM binding from 982
to 177 µs and from 1,235 to 289 µs, each close to its own bulk-loaded figures. The 8.9 s
compaction did not reproduce. The same 100,000 quads compact in 0.10 s through the
native API before and after the change, and took 0.14 s through the plugin before it.

`test_timeout_and_budget_classes` failed now and then because its one query could hit
either limit first. With both a 50 ms timeout and the default row budget, the
intermediate result of 8 billion rows exceeded the budget after about 22 ms in 19 of 20
runs, before the timeout fired. The test now checks each limit on its own. The timeout
check raises the budget out of reach with `max_rows`, and the budget check sets no
timeout and expects the budget's message.

### Current-source per-call assessment

A bounded item 33 assessment keeps the Python implementation unchanged. Source
`b310d8b4` was built in an isolated container with Rust 1.98.1 and GCC 12.2.0. The
release extension passes 285 tests with two existing skips on CPython 3.11.2, including
cancellation, transactions, stored blank-node identities, snapshots and iterator behavior.
The build instance was destroyed after its receipts were collected.

The quiet Forge comparison uses CPython 3.14.7 and pyoxigraph 0.5.11. Six fresh processes
per engine rotate their order and run on six distinct performance cores with ten warmups
and thirty measured samples. There are 105,302 input lines and 105,300 unique quads.
`in` takes 1.087 µs against 1.887 µs, a value lookup 2.030 µs against 1.359 µs, and a
subject scan 11.207 µs against 9.144 µs. The two-hop `knows` query takes 63 µs against
42 µs, `values-star` 131 µs against 120 µs, the star lookup 209 µs against 303 µs and
the employee lookup 122 µs against 134 µs. Exporting every quad through SPARQL takes
140.3 ms against 300.3 ms. Single writes cost 4.856 µs against 4.896 µs and bulk writes
4.599 µs against 4.935 µs, using 10,000 fresh triples per sample.

The value and small-query residuals are real, but small in absolute time. This assessment
does not establish a simple general change that justifies altering the binding. Item 33
retains the remaining per-call work. The current APIs keep cancellation, term identity and
snapshot behavior. No optimization was built and discarded, and no performance win is
claimed for a code change.

Nine canonical read cases agree by value. A separate unlimited full export also agrees
by value for all 105,300 rows. Its exact RDF-term hashes differ on 1,020 salary decimals
because Sparkles preserves trailing zeros while pyoxigraph normalizes their lexical
forms. Stronger checks confirm actual writes, reuse of stored blank identities, iterator
snapshots and close. The [benchmark record](../benchmarks/2026-10-25-python33-current-source-forge.json)
retains both hashes, examples, every process sample and native provenance. The raw host
`rustc` version is separate from the compiler that built the extension, and peak timed
process RSS includes accumulated writes, so it is not a read-only memory measurement.

### Per-call costs after the second pass

A second look at item 33 profiled each call on a laptop at 105,302 triples with `perf`.
The figures below come from atlas, on the same data. They compare builds of the source
before and after the changes in six interleaved rounds of fresh processes pinned to
four CPUs, and the spread of each case's rounds stayed under 5%.

The search of the base vocabulary took 45% of `in` and 15% of a value lookup. Pattern
reads now remember what the base vocabulary answered for the terms a thread asked for
last, in 1,024 slots per thread that hold the whole key, and `in` reads a `Quad` where
it is. `in` went from 0.95 to 0.50 µs, against 1.84 µs for pyoxigraph. A value lookup
went from 1.84 to 1.65 µs against 1.21 µs, and a scan of a subject stayed at 9.3 to 9.4
µs against 7.2 µs. The memo costs each thread that reads patterns about 115 KiB, and at
most 320 KiB.

The regular expression that renames generated variables in a result cache key took a
fifth of a short property path query. A key that is all ASCII is now scanned by hand,
and a key with other text still goes through the expression.
`knows-reach` went from 26.4 to 20.2 µs. The `star-lookup`, `values-star` and
`employee-docs` queries stayed within 1.5% of their earlier times. pyoxigraph was not
run for `knows-reach` on atlas. On the laptop it took 19.0 µs against 15.7 µs for the
changed build.

A sync cursor handed out every row through the path of a fetch, which on Python's main
thread is a helper thread. A fetch or a refill now decodes up to 255 further rows ahead
in one detached call, stopping once they pass one mebibyte of text, and handing out a
decoded row takes no work. A row on the main thread went from 2.75 to 1.61 µs, and a
row on another thread from 1.71 to 1.40 µs, against 0.95 µs for a row of the eager
`query`. At the time of that measurement the rows decoded ahead were held outside the
query's memory budget; item 1306 (`9cf3427f9`) moved Python lookahead rows (`OwnedRow`)
and native serialization frames onto the originating query's memory account until handoff,
keeping the 1 MiB cap as a bound on speculative decoding. The async bridge decodes a
batch in one detached call and no longer reads the plan with every batch. Its rows went
from 2.07 to 1.92 µs, since the event loop's own work per row and the memory ledger
dominate them.

`Dataset.contains_all` answers a batch of membership tests in one call, from one
snapshot. It reads a `Quad` where it is, and gives up the GIL for a batch longer than
256 quads or a dataset on disk. On quads built beforehand, a probe in a batch of 64
took 0.30 µs against 0.33 µs for `in`. With a `Quad` built for each probe, as the
benchmark does, a probe took 0.47 µs against 0.50 µs for `in` and 1.84 µs for
pyoxigraph. The batch saves little in Python because the lookup itself is most of an
`in`, and the call is not.

PyO3's reference pool takes a lock on every call into the extension once any call has
released the GIL, which is 13% of a value lookup's samples and 20% of a subject scan's.
A build with `--cfg pyo3_disable_reference_pool` has no pool. In interleaved runs on
the laptop at a load of 34 to 38 it took 10% off `in`, 11% off a value lookup, 7% off a subject scan
and 4% off a batched probe. It is not adopted, because without the pool a Python
reference that is dropped while the GIL is not held aborts the process, and the
extension has such drops. Five files of the test suite abort on that build:
`test_dataset.py`, `test_file_object_loads.py`, `test_formats_tables_describe.py`,
`test_handles.py` and `test_streaming.py`. The audit found these places, all in code
that runs detached or on a thread of its own:

* `PyFileReader` in `io.rs` holds the file object of a load, and the loader drops it
  where it finishes, including on the thread that transcodes Jena's syntaxes.
* `PyFileWriter` and `Output::File` in `io.rs` hold the file object of a dump or a
  serialization and are dropped inside the detached write.
* The reads and writes of those file objects wrap a Python exception in an I/O error,
  which the engine may drop or pass between threads before it returns.
* A stored query in `queries.rs` moves its dataset, its keyword arguments and its result
  into the closure that `interrupt::controlled` runs.
* A progress callback in `interrupt.rs` and the exception it raised are held by the
  closure that an operation's thread calls.

Adopting the build needs each of these wrapped so that its drop takes the GIL, the flag
in every build of the extension, which are `scripts/py-test.sh`, the `py:build` task,
`nix/python.nix`, the wheel workflow and the bindings benchmark, and the test suite run
on the flagged build, where a drop that was missed aborts a test.

Three costs remain under item 33. The reference pool's lock is the first. A cursor row
passes the memory ledger once per cell, which is a third of its samples, where the
result writers reserve once per row. The value lookup and the subject scan still trail
pyoxigraph.

On a dataset in memory, `quads_for_pattern` looks this package's own terms up where they
lie in their Python objects and scans by their ids. It copies no term. An rdflib term, a
`str` graph name, a triple term or a dataset on disk goes through the conversions as
before, with the same errors. The effect has not been timed, and item 33 keeps that
measurement.

### Pattern IRIs copied into quads

`quads_for_pattern` on a dataset in memory passes the IRIs of its pattern along with their
ids. Each quad gets a copy of them, where the engine used to read the same terms from the
vocabulary for every quad. In a
[paired run on atlas](../benchmarks/bindings/RESULTS.md#paired-run-of-the-per-call-paths),
the first object of a subject and predicate takes 2.35 µs against 2.54 before and 1.78 for
pyoxigraph, and a pattern of a predicate and object takes 0.90 times its earlier time.
Item 33 keeps the remaining difference.

### Graph overview

`Dataset.graph.groups(within, *, by=None, limit=None, at=None, ...)` binds the library's
`ds.graph().groups` from [U06](U06-large-graph-rendering.md#outcome). The arguments
`within`, `by` and `limit` are the members of the HTTP request, and `at` takes a commit
number or a `time:` or `snapshot:` point. The call also takes the query arguments that
bear on the view and the budgets, which are `default_graph`, `named_graphs`,
`include_inferred`, `timeout`, `max_rows`, `max_memory_bytes`, `max_rows_produced`,
`cancel`, `base_iri` and `prefixes`. It returns the answer as a dict. The queries run
without the GIL and share one deadline made from `timeout`, and a malformed request
raises `InvalidInputError`.

### Editing forms

`Dataset.forms.model`, `check` and `save` bind the library's `ds.forms()` from
[U02](U02-shape-driven-forms/SPEC.md#outcome). `model(focus, *, class_=None, settings=None,
at=None, lang=None, writable=True)` takes the resource, or the class of a new instance
as `class_`, and returns the form as the dict that the HTTP route answers. `check(change)`
and `save(change)` take the change as a dict with the members of the route's body, which
are `focus` or `class`, `changes`, `expect` and `message`. A term is a dict of the model
or a `NamedNode` or `Literal`. All three take `settings`, a dict with the members of the
`forms` setting, and the default is the shapes of the dataset's guard. Session branch
logic belongs to the server, so a session branch is edited through
`Dataset.branch(name).forms`. `check` returns the preview, the update, the `conflicts`
and the `validation`. `save` returns the receipt with the `focus` and the `branch`. When
another commit changed a field it writes nothing and raises `ConflictError` with
`code == "form-conflict"` and `fields`, where the library returns `FormSaved::Conflict`.
The calls take `timeout` and `cancel`, and the writes take `author`. A change the form
cannot take raises `InvalidInputError`. The calls run without the GIL, and a build
without the `shacl` feature raises `UnsupportedError`.

### Roadmap follow-ups (2026-10-12)

* **Plan cache** ([ROADMAP](../ROADMAP.md) item 32). The plan cache sketched in the
  Outcome above is now [X10](X10-reusable-query-plans.md). It keeps the sketch's key,
  value, count classes and invalidation, adds a text level that skips parsing, records
  which constants become parameters (triple-pattern positions, `VALUES` cells, initial
  bindings), and adds `Dataset.prepare(text)` returning a `PreparedQuery` with
  `query(bindings=...)` and `cursor(...)`. The query builder's `set_var` reaches the
  cache through its text.
* **Memory** (item 40). [X08](X08-disk-spill-and-server-memory.md) §8.2 measures a
  smaller default cache profile for datasets opened from Python, a collection of
  mimalloc's free memory after bulk loads, and mimalloc's purge delay, against the read
  process's peak of 135 MiB to pyoxigraph's 97 MiB.
* **Release work** (item 58), designed in [X12](X12-release-engineering.md):
  * *PyPI.* `python-wheels.yml` already has a publish job that runs only for a `py-v*`
    tag with the repository variable `PYPI_PUBLISH` set to `true`, through PyPI trusted
    publishing. Switching it on needs the PyPI project, the pending publisher and the
    release checklist of X12.
  * *PyPy wheels.* abi3 does not apply to PyPy, so the matrix gains per-version PyPy 3.11
    wheels built with PyO3's PyPy support, and the test suite runs on them. Behaviour that
    depends on reference counting (finalizers of cursors and transactions) is checked
    there, since PyPy collects later.
  * *Free-threaded wheels.* A `cp314t` wheel per platform, built without abi3, with the
    module declared as not using the GIL only after an audit of every `#[pyclass]` for
    shared mutable state without a lock, and with the concurrency tests run under the
    free-threaded interpreter.
  * *Async wrappers.* The initial `sparkles.aio` query, bounded cursor and transaction
    surface now includes [administration and bulk operations](#async-datasets-and-cursors).

### Async wrapper contract

Explicit async transaction end awaits the existing Rust transaction worker's teardown without holding the GIL. A cancelled commit still invokes native end so that prepublication refusal releases the writer before the coroutine returns. The wrapper does not substitute a detached drop for explicit end.

Item 58's adopted `sparkles.aio` surface keeps engine work outside the event loop.
The initial surface provides a lazy `aio.Dataset` constructor and async context
management, `query`, `select`, `ask`, `update`, `select_cursor`, `graph_cursor`,
`transaction` and `aclose`. Collected query results and terms keep their existing
native Python types. Administration and bulk operations require their own bounded
control contracts before they are added. Delivery status remains in Outcome.

Each async dataset owns one Python executor thread. It serializes native submissions
so transaction creation and dataset operations preserve the existing creator-thread
guard. The native transaction's Rust worker still owns the writer lock. This is the
concrete off-loop dispatch mechanism for the wrapper proposal above, rather than
moving engine guards between Python pool threads. Separate async datasets can run
concurrently. A handle belongs to one event loop.

Calls use private owned cancellation flags. Task cancellation sets the flag and waits
asynchronously for native execution and cleanup to settle before it propagates.
Repeated cancellation cannot abandon that work. Caller-supplied `CancelToken` flags
are combined through existing engine cancellation sources without being modified.
Native exceptions retain their class and fields when task cancellation is absent.
When a direct update or commit returns success despite a cancellation request, that
successful completion wins. The wrapper returns its result and never claims that a
published commit was rolled back. A cancellation that stops execution before
publication waits for rollback and propagates `asyncio.CancelledError`.

Async transactions commit on normal context exit and roll back on an exception while
they remain open. Admission and publication use existing controlled write options.
Task cancellation during a transaction operation rolls back its staged work before
returning. A successful commit also completes retained-handle and executor cleanup
before its result is returned. Relative timeouts are reduced by time already spent
waiting for dispatch, and transaction calls also retain the transaction deadline.

Cursors are async iterators over one bounded native batch at a time. They do not
collect the result or prefetch subsequent batches. SELECT variables retain native
`Variable` values. `stats` and `plan` are async methods, and buffered rows remain open
until delivered or explicitly discarded. An execution error after partial delivery
stays failed rather than becoming successful exhaustion. Explicit close during a
fetch cancels that fetch and settles it before releasing its resources.

Use `async with (await ds.select_cursor(...))` or explicit `await cursor.aclose()`
for deterministic early-break cleanup. Bare `async for` does not guarantee an
immediate close after `break`. Closing a dataset rejects new dataset calls and stops
its in-flight work. Idle retained cursors and transactions keep their native lifetime
and an executor lease until they close or end. Final executor join runs outside the
event loop after its last retained handle and submitted operation have settled.

The implementation needs binding-private batch and controlled-admission bridges,
with no new engine scheduler or public synchronous method signature. Acceptance
requires real native cancellation, writer admission, commit races, rollback, bounded
batches, retained handles, event-loop responsiveness and thread teardown. Standard
library fake-backend tests establish wrapper ownership rules but do not replace those
native and installed-wheel gates.

### Async datasets and cursors

`sparkles.aio` supplies the initial async dataset, query, update, cursor and transaction
surface described by the contract above. Each dataset serializes native calls on its
owned worker and binds its handles to one event loop. Queries retain native term and
result types, cursors fetch bounded batches incrementally, and explicit async close
settles submitted work and joins the last owned worker outside the event loop.
Transactions retain the native writer guard and commit or roll back before their end
is acknowledged. Successful native update and commit results survive cancellation
that loses publication.

Cancellation of a queued lazy-open waiter leaves the independent opener usable.
Foreign-loop lifecycle calls refuse before changing cleanup ownership, tokens or
buffered cursor state. Idle retained cursors and transactions remain usable after
their parent dataset closes, until they release their own leases.

The source build and a fresh offline installation of a dev-profile abi3 wheel each
pass 131 selected affected tests on Linux with CPython 3.14.7. These include the native
query, transaction, cursor, cancellation, thread and stub checks, plus observed native
writer-admission cancellation and successful native update/commit publication before
Python acknowledgement. The installed checks resolve runtime modules, type stubs and
`py.typed` from the wheel, including positive and negative async consumer typing.
The admission observation requires Linux procfs and is explicitly skipped elsewhere.
Python 3.10 typing checks also pass. Further interpreter and platform release acceptance
remains under item 58.

The [usage guide](../USAGE.md#async-datasets-and-cursors) explains configuration,
early-close behavior and cancellation. The async worker also runs file iteration,
patches, stored query updates, mappings, algorithms, projection management,
memory clones and named catalog backups. An async catalog lookup owns an
independent handle. Clone results keep their own worker after the source closes.
Algorithm statistics use the shared snapshot handle in both API variants.

The X16 Phase 1 tests load multiple files on a supported archived dataset, apply
a patch, compact, branch, clone and reopen it. Two older archives fail before
writes and retain their original manifests. A format 4 index, a headerless log
and future format or reader requirements are also refused without repair. The
release workflow collects eight abi3 wheels and the source distribution.
PyPy and free-threaded wheels remain outside v1.

### File objects through the loader (item 438)

`Dataset.load` hands a file object to the loader as `SourceData::Reader`, a stream that
the loader reads once. The binding's per-quad stream into a transaction, the temporary
copy of Jena's syntaxes and their N-Quads pipe are no longer used by `load`. An empty
dataset takes the stream through the bulk loader with parallel encoders, unless the
stream ends within 8 MiB, and a dataset that holds data takes it in one transaction.
`Dataset.replace` reads a stream ahead up to
the bulk threshold's estimate and replaces a longer one through the bounded bulk path.
Automatic and streaming mode never write a temporary file. Buffered mode decodes the
stream into memory up to `auto_buffer_bytes` and into an unnamed temporary file past it.
No loader path reads its source twice, so no other path spills.

The reader takes the GIL for each read of at most 64 KiB, and a Python exception that
`read` raises reaches the caller as itself. A load or replacement from a file object runs
on a thread of its own while the main thread waits and runs the signal handlers. The
watcher of Python's signal wakeup descriptor starts before that thread, and a signal sets
its flag. The reader then asks the main thread to run the handlers before it calls into
Python again. The store write carries `WriteOptions::before_publish`, a hook that the
store runs after parsing, indexing and validation, right before publication, for the
transaction and the bulk path. The binding's hook asks the main thread to run the
handlers and fails with `Cancelled` when one raised, so an interrupt during the request
abandons the write whatever decoder read the stream last. A handler that returns lets the
request go on, and a handler may query other datasets because the request does not
occupy the helper thread of other calls. While the request runs, the calling thread is
registered as a stream caller of the dataset, apart from the owner of an open
transaction, so a handler's write to the same dataset raises `ConflictError` at once
instead of waiting for the writer lock that the request holds. The registration holds
while the request waits for another thread's transaction or stream write and ends on
every path. The store checks the cancellation and the deadline again after
the hook, and every read of the raw stream checks them beneath the decompressor. `replace` also passes its token and timeout to
the reader, the read-ahead and the store. A signal that arrives during publication itself
can still raise after the commit. N-Triples and N-Quads streams are parsed in blocks, of
which at most two buffers exist, including the partial line carried into the next block,
and a block buffer grows from 64 KiB as it fills. The cutoffs of the transaction and the
bulk replacement count decompressed bytes, read ahead through the decoder and replayed.

`tests/test_file_object_loads.py` loads binary and text file objects in Turtle,
N-Triples, N-Quads, TriG, RDF/XML, JSON-LD, RDF Thrift and RDF Protobuf in every parse
mode. It also covers sniffed compression, exceptions from `read`, Ctrl-C during and at the
end of the stream, a signal handler that queries another dataset, Ctrl-C and a token
during a replacement, the memory of a one-triple load, buffered spilling, and loads in a
child process whose `TMPDIR` does not exist. The tests that could hang run in a child
process with a timeout. The core tests cover the two-block bound, buffered spilling and
the bulk replacement of a long stream. Two independent reviews found the commit after an
interrupt at the end of the stream and after a compressed final read, the lost interrupt
of a cold process, the deadlock of a querying handler, the replacement that ignored
Ctrl-C and its deadline, the cutoffs that counted compressed bytes and the memory costs.
A third review found the deadlock of a handler that writes the loading dataset, the
deadline that a slow handler outlived, and the decompressor reads that skipped the
controls. A fourth found that the first guard lost the caller when another thread held
the transaction slot as the request began.
Each regression test failed on the build before its fix, and
`tests/block_reader_memory.rs` counts the live block buffers with a global allocator. A 5M-triple N-Triples file object loads in 2.25 s instead of 21.07 s on atlas, and a
one-triple one in a new process takes 6.4 ms instead of 2.7 ms, which roadmap item
445 tracks. The [loading results](../benchmarks/loading/RESULTS.md#python-file-objects)
record the measurements.

### Branch administration ownership

The synchronous branch get, update and delete methods use the existing transaction
owner check for their named target before dispatching work that could wait for its
writer. The check uses the shared DatasetState identity, so aliases of the target
cannot bypass it. A refused operation leaves the transaction usable, and an operation
from another Python thread retains its ordinary wait. Memory branch alias lookup
returns an existing identity-checked handle before capturing upstream information,
while concurrent opening keeps its later cache check. The metadata guard uses only a
cached target identity, including a handle whose name is being changed. A cold branch
keeps the original operation's validation, so an unopenable branch can still be
force-deleted.

Roadmap item 754 (delivered in `bc2f6e0a9`) extended logical transaction caller
ownership checks across nested upstream fork ancestors, cycle rejection, branch listings
and deletion cleanup across Rust, Python, Node.js and raw FFI before any wait or
mutation.

### Python note argument presence

Roadmap item 755 resolved argument presence for `Branches.update`. `PyBranches::update`
now accepts a private `BranchNoteArg` extractor whose PyO3 signature default is
`BranchNoteArg::Omitted`. PyO3 evaluates that default only when the caller omits `note`,
leaving the stored note unchanged, while an explicit `note=None` passes through
`FromPyObject` as `BranchNoteArg::Clear` and calls `Dataset::set_branch_note(name, None)`.
Explicit string values still set the note, including the empty string, and any other type
raises `TypeError`, including `Ellipsis` so no sentinel value collides with Python inputs.

The runtime signature exposes `note=...` as a keyword-only parameter and agrees with
`note: str | None = ...` in `python/sparkles/_sparkles.pyi` under `mypy.stubtest` and
static `mypy` checks. Transaction-owner refusal in `PyBranches::metadata` continues to
refuse omitted, string, and explicit `None` note updates when the calling thread owns a
write transaction on that branch, while another thread waits and applies the clear after
release. Regression tests in `tests/test_handles.py`, `tests/test_catalog_transactions.py`,
and `tests/test_stubs.py` cover omission, explicit clearing, string notes, invalid types,
overlong notes, broken-branch metadata clearing, transaction-owner refusals, runtime and
stub signatures, and both memory and persistent datasets.

### Wave F and pre-v1 simplification parity

Wave F1 and F7 Part 2 added mapping cancellation and timeout propagation (`404`),
kept-classification selectors (`1339`), views and live-query handles (`425`), durable
job read, submit and cancel controls, gate controls, query-time reasoning settings, and
shared transaction snapshot statistics (`8`, `d203963dd`). Pre-v1 simplification (S4–S6)
moved `PyTransaction` onto the shared `TxnWorker` model, shared common binding helpers
through `crates/sparkles-binding-support`, routed Python exception mapping through
canonical `sparkles::error_class::ErrorCategory`, decoupled `sparkles-py` from
`sparkles-mcp` by calling transport-free `sparkles::agent_memory::AgentMemory`, and
completed full 26-handle `sparkles.aio` parity by adding the final nine async handles
(`graph`, `forms`, `agent_memory`, `evidence`, `ontology`, `jobs`, `gate`, `views`, and
`graphql`, `2506b0004`).

### Typed Arrow export

`QuerySolutions` exports its remaining rows through the Arrow PyCapsule interface.
`src/results/arrow.rs` chooses the schema and fills the buffers, and `_arrow.py` wraps
them in pyarrow arrays without copying them. [Arrow export](../USAGE.md#arrow-export) has
the type mapping.

* **The schema comes from the rows.** An Arrow stream declares its schema before its first
  batch, and SPARQL gives a variable no type. The result holds all its rows as ids, so a
  pass over each column chooses the type. The id alone classifies IRIs, blank nodes and
  inline literals. Other literals are decoded a page of 1,024 rows at a time under the
  query's memory budget, and once more when their batch is built. The pass over a column
  stops when the column can only hold terms.
* **Native columns keep values.** A column needs one datatype and exact values to be
  native. Demanding canonical lexical forms as well would turn a column of prices such as
  `1.50` into text, so a native column drops the lexical form and says so in the
  `sparkles.lexical` metadata.
* **Everything else stays a term.** A mixed column holds N-Triples terms in a dictionary.
  A struct or union of kind, value, datatype and language was not chosen, because the
  terms are already lossless and more libraries read a dictionary of strings.
* **Dictionaries belong to a batch.** Each batch has the dictionary of its own distinct
  terms, so the stream needs no memory for the terms of earlier batches.
* **The N-Triples encoding stays.** `arrow("ntriples")` gives the plain `large_string`
  columns, whose schema does not depend on the data.

`tests/test_arrow.py` covers the mapping, consumption, budgets and cancellation, IPC and
Parquet round trips, and reads by pyarrow, DuckDB and Polars. These tests skip when a
library is missing. The pinned test requirements do not include the three libraries, which
[ROADMAP](../ROADMAP.md) item 465 covers with the measurements against row iteration.

### Scope changes

**Python client for a remote server.** The non-goal in §1 left a Python client for a remote server to existing SPARQL libraries. A client in the Python package with the same API as the embedded store is now planned under [ROADMAP](../ROADMAP.md) item 468 in this spec's Roadmap follow-ups.

### Roadmap follow-ups

#### Developer ecosystem and UI workstream

These phases belong to [ROADMAP](../ROADMAP.md) item 468, the developer ecosystem and UI workstream. Each phase gets its own numbered item when it is ready to start.

**Python client for a remote server.** Give the Python package a client for a remote Sparkles server with the same API as the embedded store. Python users of a shared server currently need a generic SPARQL client.
