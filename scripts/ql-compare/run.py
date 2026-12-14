"""Cold-process answer checks under the scope created by bench-ql-ontop.sh."""

import argparse
import csv
import hashlib
import importlib.util
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import time
import xml.etree.ElementTree as ET
import zipfile
from collections import Counter
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]


def _load_bench_answers():
    spec = importlib.util.spec_from_file_location(
        "bench_answers", SCRIPTS / "bench-answers.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BENCH_ANSWERS = _load_bench_answers()
CACHE = Path("../cache")
PACKAGE = Path(os.environ.get("ONTOP_HOME", "../gcroots/ontop-cli")).resolve()
HOME = PACKAGE / "share/java/ontop"
CLI = PACKAGE / "bin/ontop"
DRIVER = PACKAGE / "bin/ontop-ql"
TIMEOUT = 60
XSD = "http://www.w3.org/2001/XMLSchema#"


def sha(path):
    with Path(path).open("rb") as src:
        digest = hashlib.sha256()
        for chunk in iter(lambda: src.read(1024 * 1024), b""):
            digest.update(chunk)
        return digest.hexdigest()


def setup(*command, cwd=".", timeout=None):
    with open("setup.log", "ab") as log:
        subprocess.run(
            command, cwd=cwd, timeout=timeout, stdout=log, stderr=log, check=True
        )


def npd():
    with tarfile.open(CACHE / "npd.tar.gz") as archive:
        root = archive.getmembers()[0].name

        def read(name):
            return archive.extractfile(f"{root}/{name}").read().decode()

        # The rows and keys are unchanged. H2 enforces foreign keys immediately
        # and the dump installs them after all its INSERT statements.
        sql = read("data/postgres/npd.psql")
        sql = re.sub(
            r"^(?:START TRANSACTION|SET .*|COMMIT);$", "", sql, flags=re.MULTILINE
        )
        Path("npd.sql").write_text(sql.replace(" DEFERRABLE INITIALLY DEFERRED", ""))
        setup(DRIVER, "npd")
        mapping = read("mappings/postgres/npd-v2-ql.obda")
        for table in ("wellbore_exploration_all", "licence_task"):
            mapping = mapping.replace(f", {table} ", f', "{table}" ')
        Path("mapping.obda").write_text(mapping)
        Path("schema.owl").write_text(read("ontology/npd-v2-ql.owl"))
        for i in range(1, 32):
            text = read(f"queries/{i:02}.rq")
            if i in (28, 29, 30):
                text = f"PREFIX xsd: <{XSD}>\n" + text
            Path(f"q{i}.rq").write_text(text)
    # No -t here. Export the virtual assertions once, without any QL inference.
    setup(
        CLI,
        "materialize",
        "-m",
        "mapping.obda",
        "-p",
        "export.properties",
        "-f",
        "ntriples",
        "-o",
        "asserted.nt",
    )
    return "mapping.obda"


def lubm():
    with zipfile.ZipFile(CACHE / "uba1.7.zip") as archive:
        archive.extractall("uba")
    Path("out").mkdir()
    setup(
        HOME / "jdk/bin/java",
        "-cp",
        "../uba/classes",
        "edu.lehigh.swat.bench.uba.Generator",
        "-univ",
        "1",
        "-index",
        "0",
        "-seed",
        "0",
        "-onto",
        "http://swat.cse.lehigh.edu/onto/univ-bench.owl",
        cwd="out",
    )
    setup(DRIVER, "lubm", CACHE / "univ-bench.owl")
    # UBA writes a literal backslash between the working directory and file name.
    setup(DRIVER, "load", *sorted(Path(".").glob("out\\*.owl")))
    source = (SCRIPTS / "bench-lubm/queries.txt").read_text()
    for block in re.split(r"^## ", source, flags=re.MULTILINE)[1:]:
        name, query = block.split("\n", 1)
        Path(f"{name}.rq").write_text(query)


def owl2bench(scale):
    Path("gen").mkdir()
    for name in (
        "OWL2Bench.jar",
        "RandomNames.xlsx",
        *[f"UNIV-BENCH-OWL2{p}.owl" for p in ("QL", "EL", "RL", "DL")],
    ):
        (Path("gen") / name).symlink_to((CACHE / name).resolve())
    setup(
        os.environ["JAVA8"],
        "-Xmx6g",
        "-jar",
        "OWL2Bench.jar",
        scale,
        "QL",
        "1",
        cwd="gen",
    )
    # The generator writes all assertions as top-level named individuals,
    # including those supplied by the original TBox. Split them exactly once.
    root = ET.parse(f"gen/OWL2QL-{scale}.owl").getroot()
    schema = ET.Element(root.tag, root.attrib)
    data = ET.Element(root.tag, root.attrib)
    for node in root:
        target = (
            data
            if node.tag == "{http://www.w3.org/2002/07/owl#}NamedIndividual"
            else schema
        )
        target.append(node)
    ET.ElementTree(schema).write("schema.owl", encoding="utf-8", xml_declaration=True)
    ET.ElementTree(data).write("data.owl", encoding="utf-8", xml_declaration=True)
    setup(DRIVER, "load", "data.owl")
    setup(
        sys.executable,
        "-I",
        SCRIPTS / "bench-owl2bench/queries.py",
        CACHE / "queries.txt",
        ".",
        "QL",
    )


def verify_smoke_csv(path):
    with Path(path).open(newline="") as src:
        rows = list(csv.reader(src))
    if rows != [["x"], ["urn:example:ada"]]:
        raise ValueError(f"CLI returned unexpected CSV rows: {rows!r}")


def smoke():
    ns = (
        'xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" '
        'xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#" '
        'xmlns:owl="http://www.w3.org/2002/07/owl#" xmlns:ex="urn:example:"'
    )
    Path("schema.owl").write_text(f"""<rdf:RDF {ns}>
      <owl:Class rdf:about="urn:example:Person"/>
      <owl:Class rdf:about="urn:example:Student">
        <rdfs:subClassOf rdf:resource="urn:example:Person"/>
      </owl:Class>
    </rdf:RDF>""")
    Path("data.owl").write_text(
        f'<rdf:RDF {ns}><ex:Student rdf:about="urn:example:ada"/></rdf:RDF>'
    )
    Path("q1.rq").write_text("SELECT ?x WHERE { ?x a <urn:example:Person> }\n")
    setup(DRIVER, "load", "data.owl")
    setup(
        CLI,
        "query",
        "-m",
        "mapping.ttl",
        "-p",
        "db.properties",
        "-t",
        "schema.owl",
        "-q",
        "q1.rq",
        "-o",
        "cli.csv",
        timeout=TIMEOUT,
    )
    verify_smoke_csv("cli.csv")


def prepare(args):
    mode = ";MODE=PostgreSQL" if args.suite == "npd" else ""
    jdbc = (
        f"jdbc.url=jdbc:h2:./db{mode}\njdbc.user=sa\n"
        "jdbc.password=\njdbc.driver=org.h2.Driver\n"
    )
    Path("db.properties").write_text(jdbc + "ontop.existentialReasoning=true\n")
    mapping = "mapping.ttl"
    if args.suite == "npd":
        # Ontop 5.5's tree-witness rewriter accepts triples, but the CLI's
        # materializer generates quad patterns even with N-Triples output.
        Path("export.properties").write_text(jdbc)
        mapping = npd()
    elif args.suite == "lubm":
        lubm()
    elif args.suite == "smoke":
        smoke()
    else:
        owl2bench(args.suite.split("-")[1])
    if not Path("asserted.nt").stat().st_size:
        raise ValueError("No asserted data")
    setup(
        args.sparkles, "load", "--create", "--loc", "ql.db", "asserted.nt", "schema.owl"
    )
    if args.rl:
        shutil.copytree("ql.db", "rl.db")
        setup(
            args.sparkles,
            "infer",
            "--loc",
            "rl.db",
            "--profile",
            "owl-rl",
            "--full",
            "--max-inferred",
            "0",
            "--threads",
            "4",
        )
    return mapping


def term(value):
    kind, text = value["type"], value["value"]
    if not isinstance(text, str):
        raise TypeError("Expected a lexical form")
    if kind == "uri":
        return ("uri", text)
    if kind != "literal":
        raise ValueError(f"Unsupported result term {kind}")
    lang = value.get("xml:lang", "").lower()
    return (
        "literal",
        text,
        lang,
        "" if lang else value.get("datatype", XSD + "string"),
    )


def canonical(result):
    header = sorted(result["head"]["vars"])
    rows = result["results"]["bindings"]
    names = set(header)
    if (
        not isinstance(rows, list)
        or len(names) != len(header)
        or any(row.keys() - names for row in rows)
    ):
        raise ValueError("Invalid projection")
    bindings = Counter(
        tuple(term(row[v]) if v in row else None for v in header) for row in rows
    )
    return header, bindings


def order_sequence(query_text, result):
    header = sorted(result["head"]["vars"])
    keys = BENCH_ANSWERS.order_keys(query_text, header)
    if not keys:
        return None
    seq = [
        tuple(BENCH_ANSWERS.term(row.get(v), True) for v in keys)
        for row in result["results"]["bindings"]
    ]
    return seq if BENCH_ANSWERS.orderable(seq) else None


def bag_digest(header, bag):
    digest = hashlib.sha256()
    digest.update((json.dumps(header) + "\n").encode())
    for line, count in sorted((json.dumps(row), count) for row, count in bag.items()):
        digest.update(f"{count}\t{line}\n".encode())
    return digest.hexdigest()


def compare_answers(ref_vars, ref_answer, got_vars, got_answer):
    match = {"agree": False}
    if ref_answer is None or got_answer is None:
        return match
    ref_bag, ref_order = ref_answer
    got_bag, got_order = got_answer
    same_header = got_vars == ref_vars
    same_order = (
        True if ref_order is None and got_order is None else ref_order == got_order
    )
    match.update(
        same_header=same_header,
        same_order=same_order,
        agree=same_header and ref_bag == got_bag and same_order,
        missing=sum((ref_bag - got_bag).values()),
        extra=sum((got_bag - ref_bag).values()),
    )
    return match


def execute(name, command, output, query_text=None):
    start = time.monotonic()
    with open(name + ".log", "wb") as log, open(name + ".stdout", "wb") as stdout:
        try:
            rc = subprocess.run(
                command, check=False, stdout=stdout, stderr=log, timeout=TIMEOUT
            ).returncode
        except subprocess.TimeoutExpired:
            return {"status": "timeout", "seconds": time.monotonic() - start}, None
    info = {"seconds": time.monotonic() - start, "exit_code": rc}
    if rc:
        return dict(info, status="failed"), None
    try:
        with open(output) as src:
            result = json.load(src)
        header, bag = canonical(result)
        order_seq = (
            order_sequence(query_text, result) if query_text is not None else None
        )
    except (OSError, KeyError, ValueError, TypeError, AttributeError) as err:
        return dict(info, status="invalid", error=str(err)), None
    info.update(
        status="ok",
        variables=header,
        rows=sum(bag.values()),
        distinct=len(bag),
        sha256=sha(output),
        bag_sha256=bag_digest(header, bag),
    )
    if order_seq is not None:
        info["order_sha256"] = hashlib.sha256(repr(order_seq).encode()).hexdigest()
    return info, (bag, order_seq)


def compare(args, mapping, query):
    name = query.stem
    query_text = query.read_text()
    entries = {"query_sha256": sha(query)}
    answers = {}
    commands = {
        "ontop": [DRIVER, "query", mapping, query, name + ".ontop.json"],
        "ql": [
            args.sparkles,
            "query",
            "--loc",
            "ql.db",
            "--reasoning",
            "demand",
            "--profile",
            "owl-ql",
            "--query",
            query,
            "--results",
            "json",
        ],
    }
    if args.rl:
        commands["rl"] = [
            args.sparkles,
            "query",
            "--loc",
            "rl.db",
            "--reasoning",
            "materialized",
            "--query",
            query,
            "--results",
            "json",
        ]
    for engine, cmd in commands.items():
        prefix = f"{name}.{engine}"
        output = prefix + (".json" if engine == "ontop" else ".stdout")
        entries[engine], answers[engine] = execute(
            prefix, cmd, output, query_text=query_text
        )
    pairs = [("ql", "ontop")]
    if args.rl:
        pairs.extend([("rl", "ontop"), ("ql", "rl")])
    for engine, reference in pairs:
        entries[f"{engine}_vs_{reference}"] = compare_answers(
            entries[reference].get("variables"),
            answers[reference],
            entries[engine].get("variables"),
            answers[engine],
        )
    if args.suite == "smoke":
        ontop_answer = answers["ontop"]
        entries["expected"] = ontop_answer is not None and ontop_answer[0] == Counter(
            {(("uri", "urn:example:ada"),): 1}
        )
    return entries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sparkles")
    parser.add_argument(
        "suite", choices=["smoke", "npd", "lubm", "owl2bench-1", "owl2bench-5"]
    )
    parser.add_argument("--queries", nargs="+")
    parser.add_argument("--rl", action="store_true")
    args = parser.parse_args()
    version = subprocess.check_output([CLI, "--version"], text=True).strip()
    print(version, flush=True)
    record = {
        "host": platform.node(),
        "kernel": platform.release(),
        "suite": args.suite,
        "started_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "harness_sha256": {
            p.name: sha(p) for p in [Path(__file__), SCRIPTS / "bench-ql-ontop.sh"]
        },
        "revision": subprocess.check_output(
            ["git", "-C", SCRIPTS, "rev-parse", "HEAD"], text=True
        ).strip(),
        "configuration": {
            "memory": "12G",
            "swap": "2G",
            "rayon_threads": 4,
            "ontop.existentialReasoning": True,
            "query_timeout_s": TIMEOUT,
            "rl": args.rl,
            "timing": "cold process wall",
        },
        "sparkles": {
            "version": subprocess.check_output(
                [args.sparkles, "--version"], text=True
            ).strip(),
            "sha256": sha(args.sparkles),
        },
        "ontop": {
            "version": version,
            "package": str(PACKAGE),
            "driver_sha256": sha(DRIVER),
            "sources": (HOME / "sources.sha256").read_text().splitlines(),
        },
        "queries": {},
    }
    if args.suite.startswith("owl2bench"):
        record["java8_sha256"] = sha(os.environ["JAVA8"])
    mapping = prepare(args)
    files = ["schema.owl", "asserted.nt", mapping, "db.properties"]
    if args.suite == "npd":
        files.extend(["export.properties", "npd.sql"])
    if args.suite != "smoke":
        suite = args.suite.split("-")[0]
        pins = (
            SCRIPTS
            / ("ql-compare" if suite == "npd" else "bench-" + suite)
            / "pins.tsv"
        )
        files += [
            CACHE / row.split("\t")[0]
            for row in pins.read_text().splitlines()
            if row and not row.startswith("#")
        ]
    record["input_sha256"] = {Path(p).name: sha(p) for p in files}
    queries = sorted(Path(".").glob("q*.rq"), key=lambda q: int(q.stem[1:]))
    expected = {"npd": 31, "lubm": 14, "smoke": 1}.get(args.suite, 10)
    if len(queries) != expected:
        raise ValueError(f"Expected {expected} queries, got {len(queries)}")
    if args.queries:
        queries = [q for q in queries if q.stem in args.queries]
        if {q.stem for q in queries} != set(args.queries):
            parser.error("Unknown query for this suite")
    passed = True
    for query in queries:
        entry = compare(args, mapping, query)
        record["queries"][query.stem] = entry
        passed &= entry["ql_vs_ontop"]["agree"] and entry.get("expected", True)
        print(
            query.stem,
            {
                k: v.get("rows", v["status"])
                for k, v in entry.items()
                if k in ("ontop", "ql", "rl")
            },
            entry["ql_vs_ontop"],
            flush=True,
        )
    record["ql_pass"] = passed
    with Path("record.json").open("x") as out:
        json.dump(record, out, indent=2, sort_keys=True)
        out.write("\n")
    Path("record.json").chmod(0o444)
    if args.rl and any(q["rl"]["status"] != "ok" for q in record["queries"].values()):
        return 1
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
