#!/usr/bin/env python3
"""Refetchable UniProt Swiss-Prot + TrEMBL RDF benchmark harness (Sparkles vs QLever).

Parses UniProt's official `RELEASE.meta4` metalink manifest (per-file sizes, MD5 checksums,
and US/CH HTTPS mirrors), converts RDF/XML shards into named-graph N-Quads (`.nq.zst`) using
official UniProt graph URIs, and evaluates official SIB UniProt SPARQL queries plus a core
named-graph / UNION / FILTER / REGEX query suite.
"""

from __future__ import annotations

import argparse
import gzip
import json
import lzma
import re
import shlex
import shutil
import subprocess
import sys
import urllib.request
import xml.etree.ElementTree as ET
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_scale_common as common  # noqa: E402

UNIPROT_RDF_BASE = "https://ftp.uniprot.org/pub/databases/uniprot/current_release/rdf"
UNIPROT_META4_URL = f"{UNIPROT_RDF_BASE}/RELEASE.meta4"
SIB_EXAMPLES_API = "https://api.github.com/repos/sib-swiss/sparql-examples/contents/examples/UniProt"
SIB_EXAMPLES_RAW = "https://raw.githubusercontent.com/sib-swiss/sparql-examples/master/examples/UniProt"

SUPPORTING_GRAPHS = {
    "core.owl": "http://purl.uniprot.org/core",
    "databases.rdf.xz": "http://sparql.uniprot.org/databases",
    "diseases.rdf.xz": "http://sparql.uniprot.org/diseases",
    "enzyme.rdf.xz": "http://sparql.uniprot.org/enzymes",
    "enzyme-hierarchy.rdf.xz": "http://sparql.uniprot.org/enzymes",
    "go.owl.xz": "http://sparql.uniprot.org/go",
    "go-hierarchy.owl.xz": "http://sparql.uniprot.org/go",
    "journals.rdf.xz": "http://sparql.uniprot.org/journal",
    "keywords.rdf.xz": "http://sparql.uniprot.org/keywords",
    "keywords-hierarchy.rdf.xz": "http://sparql.uniprot.org/keywords",
    "locations.rdf.xz": "http://sparql.uniprot.org/locations",
    "locations-hierarchy.rdf.xz": "http://sparql.uniprot.org/locations",
    "pathways.rdf.xz": "http://sparql.uniprot.org/pathways",
    "pathways-hierarchy.rdf.xz": "http://sparql.uniprot.org/pathways",
    "proteomes.rdf.xz": "http://sparql.uniprot.org/proteomes",
    "taxonomy.rdf.xz": "http://sparql.uniprot.org/taxonomy",
    "taxonomy-hierarchy.rdf.xz": "http://sparql.uniprot.org/taxonomy",
    "tissues.rdf.xz": "http://sparql.uniprot.org/tissues",
}

SMOKE_FILES = [
    "core.owl",
    "databases.rdf.xz",
    "diseases.rdf.xz",
    "enzyme.rdf.xz",
    "keywords.rdf.xz",
    "locations.rdf.xz",
    "tissues.rdf.xz",
    "taxonomy.rdf.xz",
    "uniprotkb_reviewed_archea_thermoproteati_1783275_0.rdf.xz",
]

SCALE_EST_GIB = {
    "smoke": 8.0,
    "swissprot": 55.0,
    "swissprot+trembl-100m": 95.0,
    "swissprot+trembl-1b": 180.0,
}

UP_PREFIXES = """PREFIX up: <http://purl.uniprot.org/core/>
PREFIX taxon: <http://purl.uniprot.org/taxonomy/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
"""

# 12 core named-graph, UNION, FILTER, REGEX, and hierarchy queries over UniProt RDF
CORE_UNIPROT_QUERIES: dict[str, str] = {
    "up-q01-taxa-count": UP_PREFIXES + """
SELECT (COUNT(?taxon) AS ?n)
FROM <http://sparql.uniprot.org/taxonomy>
WHERE { ?taxon a up:Taxon . }
""",
    "up-q02-reviewed-proteins-count": UP_PREFIXES + """
SELECT (COUNT(?protein) AS ?n)
FROM <http://sparql.uniprot.org/uniprot>
WHERE { ?protein a up:Protein ; up:reviewed true . }
""",
    "up-q03-protein-organism-join": UP_PREFIXES + """
SELECT ?taxon ?name (COUNT(?protein) AS ?proteins)
WHERE {
  GRAPH <http://sparql.uniprot.org/uniprot> {
    ?protein a up:Protein ; up:reviewed true ; up:organism ?taxon .
  }
  GRAPH <http://sparql.uniprot.org/taxonomy> {
    ?taxon up:scientificName ?name .
  }
}
GROUP BY ?taxon ?name
ORDER BY DESC(?proteins) ASC(?name)
LIMIT 50
""",
    "up-q04-disease-regex-filter": UP_PREFIXES + """
SELECT ?disease ?label
FROM <http://sparql.uniprot.org/diseases>
WHERE {
  ?disease a up:Disease ; skos:prefLabel ?label .
  FILTER(REGEX(STR(?label), "cancer|carcinoma|leukemia", "i"))
}
ORDER BY ASC(?label)
LIMIT 100
""",
    "up-q05-enzyme-union-names": UP_PREFIXES + """
SELECT ?ec ?name
FROM <http://sparql.uniprot.org/enzymes>
WHERE {
  ?ec a up:Enzyme .
  { ?ec skos:prefLabel ?name . }
  UNION
  { ?ec skos:altLabel ?name . }
  FILTER(REGEX(STR(?name), "kinase", "i"))
}
ORDER BY ASC(?ec) ASC(?name)
LIMIT 200
""",
    "up-q06-keyword-protein-join": UP_PREFIXES + """
SELECT ?kwLabel (COUNT(DISTINCT ?protein) AS ?proteins)
WHERE {
  GRAPH <http://sparql.uniprot.org/keywords> {
    ?kw a up:Concept ; skos:prefLabel ?kwLabel .
    FILTER(REGEX(STR(?kwLabel), "membrane|transport", "i"))
  }
  GRAPH <http://sparql.uniprot.org/uniprot> {
    ?protein a up:Protein ; up:classifiedWith ?kw .
  }
}
GROUP BY ?kwLabel
ORDER BY DESC(?proteins) ASC(?kwLabel)
LIMIT 50
""",
    "up-q07-subcellular-locations": UP_PREFIXES + """
SELECT ?loc ?label ?parent
FROM <http://sparql.uniprot.org/locations>
WHERE {
  ?loc a up:Cellular_Component ; skos:prefLabel ?label .
  OPTIONAL { ?loc up:partOf ?parent . }
}
ORDER BY ASC(?label)
LIMIT 200
""",
    "up-q08-protein-mnemonic-regex": UP_PREFIXES + """
SELECT ?protein ?mnemonic
FROM <http://sparql.uniprot.org/uniprot>
WHERE {
  ?protein a up:Protein ; up:mnemonic ?mnemonic .
  FILTER(REGEX(?mnemonic, "^[A-Z0-9]+_HUMAN$"))
}
ORDER BY ASC(?mnemonic)
LIMIT 200
""",
    "up-q09-named-graph-sizes": """
SELECT ?g (COUNT(*) AS ?quads)
WHERE { GRAPH ?g { ?s ?p ?o } }
GROUP BY ?g
ORDER BY DESC(?quads) ASC(?g)
""",
    "up-q10-protein-annotation-union": UP_PREFIXES + """
SELECT ?protein ?annType (COUNT(?ann) AS ?n)
FROM <http://sparql.uniprot.org/uniprot>
WHERE {
  ?protein a up:Protein ; up:reviewed true ; up:annotation ?ann .
  { ?ann a up:Function_Annotation . BIND("function" AS ?annType) }
  UNION
  { ?ann a up:Catalytic_Activity_Annotation . BIND("catalytic" AS ?annType) }
  UNION
  { ?ann a up:Disease_Annotation . BIND("disease" AS ?annType) }
}
GROUP BY ?protein ?annType
ORDER BY DESC(?n) ASC(?protein)
LIMIT 100
""",
    "up-q11-taxonomy-descendants": UP_PREFIXES + """
SELECT ?taxon ?name
FROM <http://sparql.uniprot.org/taxonomy>
WHERE {
  ?taxon rdfs:subClassOf+ taxon:2157 ;
         up:scientificName ?name .
  FILTER(REGEX(STR(?name), "^[A-M]", "i"))
}
ORDER BY ASC(?name)
LIMIT 200
""",
    "up-q12-cross-graph-enzyme-protein": UP_PREFIXES + """
SELECT ?ec ?ecLabel (COUNT(DISTINCT ?protein) AS ?proteins)
WHERE {
  GRAPH <http://sparql.uniprot.org/uniprot> {
    ?protein a up:Protein ; up:enzyme ?ec .
  }
  GRAPH <http://sparql.uniprot.org/enzymes> {
    ?ec skos:prefLabel ?ecLabel .
  }
}
GROUP BY ?ec ?ecLabel
ORDER BY DESC(?proteins) ASC(?ecLabel)
LIMIT 50
""",
}


def all_urls() -> list[str]:
    return [
        UNIPROT_META4_URL,
        f"{UNIPROT_RDF_BASE}/core.owl",
        f"{UNIPROT_RDF_BASE}/taxonomy.rdf.xz",
        SIB_EXAMPLES_API,
        f"{SIB_EXAMPLES_RAW}/1_select_all_taxa_used_in_uniprot.ttl",
    ]


def graph_for_file(filename: str) -> str:
    if filename in SUPPORTING_GRAPHS:
        return SUPPORTING_GRAPHS[filename]
    if filename.startswith("uniprotkb_reviewed_") or filename.startswith("uniprotkb_unreviewed_"):
        return "http://sparql.uniprot.org/uniprot"
    if filename.startswith("uniparc_"):
        return "http://sparql.uniprot.org/uniparc"
    if filename.startswith("uniref"):
        return "http://sparql.uniprot.org/uniref"
    if filename.startswith("uniprotkb_obsolete_"):
        return "http://sparql.uniprot.org/obsolete"
    if filename.startswith("citations"):
        return "http://sparql.uniprot.org/citations"
    return "http://sparql.uniprot.org/uniprot"


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="uniprot.py",
        description="UniProt Swiss-Prot + TrEMBL RDF benchmark harness (Sparkles vs QLever + reference hooks).",
    )
    common.add_common_args(p, suite="uniprot", default_scale="swissprot")
    p.add_argument(
        "--trembl-shards",
        type=int,
        default=0,
        help="explicit number of TrEMBL unreviewed shards to include (overrides scale default when > 0)",
    )
    p.add_argument(
        "--sib-queries",
        type=int,
        default=25,
        help="number of non-federated official SIB UniProt SPARQL queries to fetch alongside the 12 core queries (default: 25)",
    )
    p.add_argument(
        "--include-federated",
        action="store_true",
        help="include SIB queries containing SERVICE federation clauses (default: excluded for offline single-host benchmarks)",
    )
    return p


def parse_meta4(meta4_path: Path) -> list[dict[str, str | int | None]]:
    ns = {"m": "urn:ietf:params:xml:ns:metalink"}
    root = ET.parse(meta4_path).getroot()
    files: list[dict[str, str | int | None]] = []
    for fnode in root.findall(".//m:file", ns):
        name = fnode.get("name", "")
        size_el = fnode.find("m:size", ns)
        md5_el = fnode.find("m:hash[@type='md5']", ns)
        urls = [u.text.strip() for u in fnode.findall("m:url", ns) if u.text and u.text.strip().startswith("https://")]
        if not urls:
            urls = [f"{UNIPROT_RDF_BASE}/{name}"]
        files.append(
            {
                "name": name,
                "size": int(size_el.text) if size_el is not None and size_el.text and size_el.text.isdigit() else 0,
                "md5": md5_el.text.strip() if md5_el is not None and md5_el.text else None,
                "url": urls[0],
            }
        )
    return files


def select_meta4_files(entries: list[dict[str, str | int | None]], scale: str, trembl_shards: int) -> list[dict[str, str | int | None]]:
    by_name = {str(e["name"]): e for e in entries}
    if scale == "smoke":
        picked = [by_name[n] for n in SMOKE_FILES if n in by_name]
        if not picked:
            picked = [e for e in entries if str(e["name"]) in SUPPORTING_GRAPHS][:8]
        return picked

    picked = [e for e in entries if str(e["name"]) in SUPPORTING_GRAPHS]
    picked += sorted(
        (e for e in entries if str(e["name"]).startswith("uniprotkb_reviewed_")),
        key=lambda e: str(e["name"]),
    )
    extra_trembl = trembl_shards
    if extra_trembl == 0:
        if scale == "swissprot+trembl-100m":
            extra_trembl = 2
        elif scale == "swissprot+trembl-1b":
            extra_trembl = 12
    if extra_trembl > 0:
        unrev = sorted(
            (e for e in entries if str(e["name"]).startswith("uniprotkb_unreviewed_")),
            key=lambda e: (int(e["size"] or 0), str(e["name"])),
        )
        picked += unrev[:extra_trembl]
    return picked


_TURTLE_HEADER_RE = re.compile(r"^(?:@prefix\b|@base\b|prefix\s+[A-Za-z0-9_-]*:|base\s+<)", re.I)


def sniff_rdf_syntax(src: Path) -> str | None:
    """Detect Turtle syntax inside misnamed shards such as `*-hierarchy.rdf.xz`."""
    try:
        if src.name.endswith(".xz"):
            with lzma.open(src, "rb") as fh:
                head = fh.read(4096)
        elif src.name.endswith(".gz"):
            with gzip.open(src, "rb") as fh:
                head = fh.read(4096)
        else:
            with src.open("rb") as fh:
                head = fh.read(4096)
    except OSError:
        return None
    text = head.decode("utf-8", errors="replace").lstrip("\ufeff")
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith(("<?xml", "<rdf:RDF", "<!DOCTYPE", "<!--")):
            return None
        if _TURTLE_HEADER_RE.match(line):
            return "ttl"
        return None
    return None


def convert_rdfxml_to_nq_zst(src: Path, graph_uri: str, dest: Path, sparkles_bin: str, dry_run: bool) -> Path:
    if dest.exists() and not dry_run:
        return dest
    if dry_run:
        common.log(f"[dry-run] convert {src.name} -> {dest.name} (GRAPH <{graph_uri}>)")
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    part = dest.with_suffix(".zst.part")
    zstd = shutil.which("zstd") or "zstd"
    # Stream RDF/XML or Turtle -> N-Triples via `sparkles convert`, attach named graph IRI, compress with zstd
    syntax = sniff_rdf_syntax(src)
    conv_cmd = [sparkles_bin, "convert", str(src), "--output", "nt"]
    if syntax:
        conv_cmd += ["--syntax", syntax]
    conv = subprocess.Popen(conv_cmd, stdout=subprocess.PIPE)
    enc = subprocess.Popen([zstd, "-q", "-T0", "-f", "-o", str(part)], stdin=subprocess.PIPE)
    assert conv.stdout is not None and enc.stdin is not None
    graph_suffix = f" <{graph_uri}> .\n".encode("utf-8")
    try:
        for line in conv.stdout:
            stripped = line.rstrip(b"\r\n")
            if not stripped or stripped.startswith(b"#"):
                continue
            if stripped.endswith(b" ."):
                enc.stdin.write(stripped[:-2] + graph_suffix)
            elif stripped.endswith(b"."):
                enc.stdin.write(stripped[:-1] + graph_suffix)
    finally:
        enc.stdin.close()
        conv.stdout.close()
        c_rc = conv.wait()
        e_rc = enc.wait()
        if c_rc != 0 or e_rc != 0:
            part.unlink(missing_ok=True)
            common.die(f"converting {src.name} to N-Quads failed (convert={c_rc}, zstd={e_rc})")
    part.replace(dest)
    return dest


def materialize_queries(workdir: Path, sib_limit: int, include_federated: bool, dry_run: bool) -> list[tuple[str, Path]]:
    qout_dir = workdir / "queries"
    queries: list[tuple[str, Path]] = []

    for qname, text in CORE_UNIPROT_QUERIES.items():
        qpath = qout_dir / f"{qname}.rq"
        if not dry_run:
            qout_dir.mkdir(parents=True, exist_ok=True)
            qpath.write_text(text.lstrip())
        queries.append((qname, qpath))

    if dry_run:
        common.log(
            f"[dry-run] UniProt queries: {len(CORE_UNIPROT_QUERIES)} core + up to {sib_limit} official SIB queries from {SIB_EXAMPLES_API}"
        )
        return queries

    if sib_limit > 0:
        try:
            req = urllib.request.Request(SIB_EXAMPLES_API, headers={"User-Agent": "sparkles-bench-scale/1.0"})
            with urllib.request.urlopen(req, timeout=20) as resp:
                listing = json.loads(resp.read().decode("utf-8"))
        except Exception as exc:  # noqa: BLE001
            common.log(f"warning: could not fetch SIB query listing ({exc}); using {len(queries)} core UniProt queries")
            return queries

        fetched = 0
        for item in listing:
            if not isinstance(item, dict) or not str(item.get("name", "")).endswith(".ttl"):
                continue
            dl = item.get("download_url")
            if not dl:
                continue
            raw_dest = workdir / "download" / "sib-queries" / item["name"]
            common.download_file(dl, raw_dest, dry_run=False)
            ttl = raw_dest.read_text(errors="replace")
            m = re.search(r'sh:select\s+"""(.*?)"""', ttl, re.S)
            if not m:
                continue
            sparql = m.group(1).strip()
            if not include_federated and re.search(r"\bSERVICE\b", sparql, re.I):
                continue
            stem = re.sub(r"[^A-Za-z0-9_-]+", "_", Path(item["name"]).stem)[:48]
            qname = f"sib-{stem}"
            qpath = qout_dir / f"{qname}.rq"
            qpath.write_text(sparql + "\n")
            queries.append((qname, qpath))
            fetched += 1
            if fetched >= sib_limit:
                break
        common.log(f"materialized {fetched} official SIB UniProt queries (+ {len(CORE_UNIPROT_QUERIES)} core)")

    return queries


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    scale = args.scale
    if scale not in SCALE_EST_GIB:
        common.die(f"unsupported UniProt scale {scale!r} (expected: {', '.join(SCALE_EST_GIB)})", 2)
    workdir = common.resolve_workdir("uniprot", scale, args.workdir)
    meta4_path = workdir / "download" / "RELEASE.meta4"
    nq_dir = workdir / "data"

    if args.dry_run:
        common.log(f"[dry-run] UniProt scale={scale} trembl_shards={args.trembl_shards} (est_peak_disk≈{SCALE_EST_GIB[scale]} GiB)")
        common.log(f"[dry-run] metalink_manifest={UNIPROT_META4_URL}")
        common.log(f"[dry-run] supporting_graphs={len(SUPPORTING_GRAPHS)} named graphs -> N-Quads (.nq.zst)")

    if args.action == "clean":
        common.clean_workdir(workdir, scope=args.clean_scope, purge_results=args.purge_results, dry_run=args.dry_run)
        return 0
    if args.action == "verify":
        common.verify_workdir(workdir, dry_run=args.dry_run)
        return 0

    data_files: list[Path] = []
    if args.action in ("fetch", "all"):
        common.download_file(UNIPROT_META4_URL, meta4_path, dry_run=args.dry_run)
        if args.dry_run:
            data_files = [nq_dir / f"uniprot-{scale}.nq.zst"]
        else:
            entries = parse_meta4(meta4_path)
            chosen = select_meta4_files(entries, scale, args.trembl_shards)
            common.log(f"selected {len(chosen)} UniProt RDF files ({sum(int(e['size'] or 0) for e in chosen) >> 20} MiB compressed)")
            sp_bin = common.stage_sparkles_binary(args.sparkles, workdir)
            checksums: dict[str, str] = {}
            for entry in chosen:
                fname = str(entry["name"])
                raw = workdir / "download" / fname
                digest = common.download_file(str(entry["url"]), raw, expected_md5=str(entry["md5"]) if entry["md5"] else None)
                checksums[str(raw.relative_to(workdir))] = digest
                out_nq = nq_dir / (re.sub(r"\.(rdf|owl)(\.xz)?$", "", fname) + ".nq.zst")
                convert_rdfxml_to_nq_zst(raw, graph_for_file(fname), out_nq, sp_bin, dry_run=False)
                checksums[str(out_nq.relative_to(workdir))] = common.sha256_file(out_nq)
                data_files.append(out_nq)
            common.record_checksums(workdir, checksums)
        materialize_queries(workdir, args.sib_queries, args.include_federated, dry_run=args.dry_run)

    if args.action in ("run", "all"):
        if not data_files:
            data_files = sorted(nq_dir.glob("*.nq.zst")) if nq_dir.exists() else [nq_dir / f"uniprot-{scale}.nq.zst"]
        queries = materialize_queries(workdir, args.sib_queries, args.include_federated, dry_run=args.dry_run)
        # All UniProt shards are loaded into named graphs (http://sparql.uniprot.org/...),
        # leaving the default graph empty. Official SIB UniProt SPARQL queries evaluate bare
        # triple patterns under union-default-graph semantics (matching sparql.uniprot.org and
        # QLever's default behavior), while explicit FROM/GRAPH clauses in CORE_UNIPROT_QUERIES
        # still scope to their specified named graphs.
        spec = common.SuiteRunSpec(
            suite="uniprot",
            scale=scale,
            dataset_name="uniprot",
            data_files=data_files,
            data_format="nq",
            data_license="CC-BY-4.0 (UniProt Consortium)",
            data_params=f"scale={scale} trembl_shards={args.trembl_shards}",
            queries=queries,
            sparkles_serve_args=["--union-default-graph"],
            qlever_settings={"num-triples-per-batch": 10_000_000, "ascii-prefixes-only": True},
            license_notes=["UniProt RDF: CC-BY-4.0; SIB SPARQL examples: CC0-1.0"],
        )
        common.run_benchmark_suite(spec, args, workdir)
        common.finalize_workdir(
            workdir,
            verify=(args.action == "all"),
            clean_after=args.clean_after,
            dry_run=args.dry_run,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
