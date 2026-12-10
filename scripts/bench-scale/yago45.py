#!/usr/bin/env python3
"""Refetchable YAGO 4.5 Full + RDF-star / SPARQL 1.2 benchmark harness (Sparkles vs QLever).

Fetches official YAGO 4.5 releases (`yago-4.5.0.2-tiny.zip` or `yago-4.5.0.2.zip`) from
`yago-knowledge.org`, converts asserted Turtle facts into standard N-Triples (`yago-base.nt.zst`)
for head-to-head Sparkles vs QLever comparison, translates YAGO 4.5's `.ntx` meta-facts into
canonical W3C RDF 1.2 triple-term reifications (`_:r rdf:reifies <<( s p o )>> .`), and
evaluates 8 base KG/taxonomy queries plus 8 curated SPARQL 1.2 triple-term / qualifier /
provenance queries.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import re
import shutil
import subprocess
import sys
import zipfile
import zlib
from collections.abc import Iterable, Iterator
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import common  # noqa: E402

YAGO45_BASE = "https://yago-knowledge.org/data/yago4.5"
YAGO45_URLS = {
    "tiny": f"{YAGO45_BASE}/yago-4.5.0.2-tiny.zip",
    "full": f"{YAGO45_BASE}/yago-4.5.0.2.zip",
}
YAGO45_EST_GIB = {
    "tiny": 3.0,
    "full": 48.0,
}

RDF_REIFIES = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>"

YAGO_PREFIXES = """PREFIX yago: <http://yago-knowledge.org/resource/>
PREFIX schema: <http://schema.org/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX prov: <http://www.w3.org/ns/prov#>
"""

# 8 base KG / taxonomy / multi-hop queries (standard SPARQL 1.1: Sparkles vs QLever head-to-head)
BASE_QUERIES: dict[str, str] = {
    "yago-q01-top-classes": YAGO_PREFIXES + """
SELECT ?cls (COUNT(?e) AS ?instances)
WHERE { ?e rdf:type ?cls . }
GROUP BY ?cls
ORDER BY DESC(?instances) ASC(?cls)
LIMIT 50
""",
    "yago-q02-subclass-hierarchy": YAGO_PREFIXES + """
SELECT ?sub ?label
WHERE {
  ?sub rdfs:subClassOf+ schema:Person .
  OPTIONAL { ?sub rdfs:label ?label . FILTER(LANG(?label) = "en") }
}
ORDER BY ASC(?sub)
LIMIT 200
""",
    "yago-q03-countries-population": YAGO_PREFIXES + """
SELECT ?country ?label ?pop ?capital
WHERE {
  ?country rdf:type schema:Country ;
           yago:populationNumber ?pop .
  OPTIONAL { ?country rdfs:label ?label . FILTER(LANG(?label) = "en") }
  OPTIONAL { ?country yago:capital ?capital . }
  FILTER(?pop > 10000000)
}
ORDER BY DESC(?pop) ASC(?country)
LIMIT 100
""",
    "yago-q04-country-organizations": YAGO_PREFIXES + """
SELECT ?org (COUNT(DISTINCT ?country) AS ?members)
WHERE {
  ?country rdf:type schema:Country ;
           schema:memberOf ?org .
}
GROUP BY ?org
ORDER BY DESC(?members) ASC(?org)
LIMIT 50
""",
    "yago-q05-person-birthplace-country": YAGO_PREFIXES + """
SELECT ?country (COUNT(DISTINCT ?person) AS ?born)
WHERE {
  ?person rdf:type schema:Person ;
          schema:birthPlace ?place .
  ?place schema:containedInPlace+ ?country .
  ?country rdf:type schema:Country .
}
GROUP BY ?country
ORDER BY DESC(?born) ASC(?country)
LIMIT 50
""",
    "yago-q06-multilingual-labels": YAGO_PREFIXES + """
SELECT ?e ?en ?fr ?de
WHERE {
  ?e rdf:type schema:Country ;
     rdfs:label ?en .
  FILTER(LANG(?en) = "en")
  OPTIONAL { ?e rdfs:label ?fr . FILTER(LANG(?fr) = "fr") }
  OPTIONAL { ?e rdfs:label ?de . FILTER(LANG(?de) = "de") }
}
ORDER BY ASC(?en)
LIMIT 200
""",
    "yago-q07-person-awards-optional": YAGO_PREFIXES + """
SELECT ?person ?name (COUNT(DISTINCT ?award) AS ?awards)
WHERE {
  ?person rdf:type schema:Person ;
          yago:award ?award .
  OPTIONAL { ?person rdfs:label ?name . FILTER(LANG(?name) = "en") }
}
GROUP BY ?person ?name
ORDER BY DESC(?awards) ASC(?person)
LIMIT 100
""",
    "yago-q08-sameas-wikidata-links": YAGO_PREFIXES + """
SELECT ?cls (COUNT(DISTINCT ?wd) AS ?wdLinks)
WHERE {
  ?e rdf:type ?cls ;
     owl:sameAs ?wd .
  FILTER(STRSTARTS(STR(?wd), "http://www.wikidata.org/entity/"))
}
GROUP BY ?cls
ORDER BY DESC(?wdLinks) ASC(?cls)
LIMIT 50
""",
}

# 8 SPARQL 1.2 RDF-star triple-term / qualifier / provenance queries over YAGO 4.5 meta-facts
SPARQL12_QUERIES: dict[str, str] = {
    "yago-star-q01-qualified-predicates": YAGO_PREFIXES + """
SELECT ?p (COUNT(?r) AS ?qualifiers)
WHERE {
  ?r rdf:reifies ?t ;
     ?qp ?qv .
  FILTER(isTRIPLE(?t))
  BIND(PREDICATE(?t) AS ?p)
}
GROUP BY ?p
ORDER BY DESC(?qualifiers) ASC(?p)
LIMIT 50
""",
    "yago-star-q02-temporal-membership": YAGO_PREFIXES + """
SELECT ?entity ?org ?start ?end
WHERE {
  << ?entity schema:memberOf ?org >> schema:startDate ?start .
  OPTIONAL { << ?entity schema:memberOf ?org >> schema:endDate ?end . }
}
ORDER BY ASC(?start) ASC(?entity) ASC(?org)
LIMIT 200
""",
    "yago-star-q03-population-history": YAGO_PREFIXES + """
SELECT ?place ?pop ?start
WHERE {
  << ?place yago:populationNumber ?pop >> schema:startDate ?start .
  FILTER(?start >= "2000-01-01T00:00:00Z"^^xsd:dateTime)
}
ORDER BY DESC(?pop) ASC(?place)
LIMIT 200
""",
    "yago-star-q04-asserted-plus-qualified-join": YAGO_PREFIXES + """
SELECT ?country ?org ?start ?end
WHERE {
  ?country rdf:type schema:Country ;
           schema:memberOf ?org .
  << ?country schema:memberOf ?org >> schema:startDate ?start .
  OPTIONAL { << ?country schema:memberOf ?org >> schema:endDate ?end . }
}
ORDER BY ASC(?country) ASC(?start)
LIMIT 200
""",
    "yago-star-q05-triple-term-deconstruct": YAGO_PREFIXES + """
SELECT ?s ?p ?o ?start
WHERE {
  ?r rdf:reifies ?tt ;
     schema:startDate ?start .
  FILTER(isTRIPLE(?tt))
  BIND(SUBJECT(?tt) AS ?s)
  BIND(PREDICATE(?tt) AS ?p)
  BIND(OBJECT(?tt) AS ?o)
  FILTER(?start >= "1950-01-01T00:00:00Z"^^xsd:dateTime && ?start < "2000-01-01T00:00:00Z"^^xsd:dateTime)
}
ORDER BY ASC(?start) ASC(?s)
LIMIT 200
""",
    "yago-star-q06-most-annotated-entities": YAGO_PREFIXES + """
SELECT ?s (COUNT(DISTINCT ?r) AS ?metaFacts)
WHERE {
  ?r rdf:reifies ?tt ;
     ?qp ?qv .
  FILTER(isTRIPLE(?tt))
  BIND(SUBJECT(?tt) AS ?s)
}
GROUP BY ?s
ORDER BY DESC(?metaFacts) ASC(?s)
LIMIT 50
""",
    "yago-star-q07-ended-facts-duration": YAGO_PREFIXES + """
SELECT ?s ?p ?o ?start ?end
WHERE {
  ?r rdf:reifies ?tt ;
     schema:startDate ?start ;
     schema:endDate ?end .
  FILTER(isTRIPLE(?tt))
  FILTER(?end > ?start)
  BIND(SUBJECT(?tt) AS ?s)
  BIND(PREDICATE(?tt) AS ?p)
  BIND(OBJECT(?tt) AS ?o)
}
ORDER BY ASC(?start) ASC(?end) ASC(?s)
LIMIT 200
""",
    "yago-star-q08-triple-constructor-match": YAGO_PREFIXES + """
SELECT ?country ?leader ?start
WHERE {
  ?country rdf:type schema:Country ;
           yago:leader ?leader .
  BIND(TRIPLE(?country, yago:leader, ?leader) AS ?tt)
  ?r rdf:reifies ?tt ;
     schema:startDate ?start .
}
ORDER BY DESC(?start) ASC(?country)
LIMIT 100
""",
}

PREFIX_RE = re.compile(r"^@prefix\s+([A-Za-z0-9_-]*):\s*<([^>]+)>\s*\.\s*$")
NTX_STAR_RE = re.compile(r"^<<\s*(\S+)\s+(\S+)\s+(.+?)\s*>>\s+(\S+)\s+(.+?)\s*\.?\s*$")


def all_urls() -> list[str]:
    return [YAGO45_URLS["tiny"], YAGO45_URLS["full"]]


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="yago45.py",
        description="YAGO 4.5 Full + RDF-star / SPARQL 1.2 benchmark harness (Sparkles vs QLever + reference hooks).",
    )
    common.add_common_args(p, suite="yago45", default_scale="tiny")
    p.add_argument(
        "--query-mode",
        default="base",
        choices=("base", "rdf12", "both"),
        help="query mix: base (8 SPARQL 1.1 queries, default for QLever compatibility), rdf12 (8 SPARQL 1.2 triple-term queries, Sparkles-only), or both (16, Sparkles-only)",
    )
    p.add_argument(
        "--slice",
        dest="triple_slice",
        default="",
        help="optional subject-hash sample size over YAGO 4.5 full (e.g. 10m, 100m)",
    )
    return p


def _expand_prefixed(tok: str, prefixes: dict[str, str]) -> str:
    if tok.startswith(("<", '"', "_:")):
        return tok
    if ":" in tok:
        pfx, local = tok.split(":", 1)
        if pfx in prefixes:
            return f"<{prefixes[pfx]}{local}>"
    return tok


def _expand_literal_dt(tok: str, prefixes: dict[str, str]) -> str:
    if "^^" in tok and not tok.endswith(">"):
        val, dt = tok.rsplit("^^", 1)
        return f"{val}^^{_expand_prefixed(dt, prefixes)}"
    return _expand_prefixed(tok, prefixes)


def _reifier_bnode(s: str, p: str, o: str) -> str:
    digest = hashlib.blake2b(f"{s}\0{p}\0{o}".encode("utf-8"), digest_size=12).hexdigest()
    return f"_:ym_{digest}"


def iter_ntx_reifications(
    lines: Iterable[str],
    seen_reifiers: set[str],
    *,
    slice_n: int | None = None,
    threshold: int = 1 << 32,
) -> Iterator[tuple[str, bool]]:
    """Yield canonical W3C RDF 1.2 N-Triples lines, grouping qualifiers for the same (s, p, o) on one shared reifier."""
    prefixes: dict[str, str] = {}
    crc = zlib.crc32
    for raw in lines:
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        pm = PREFIX_RE.match(line)
        if pm:
            prefixes[pm.group(1)] = pm.group(2)
            continue
        sm = NTX_STAR_RE.match(line)
        if not sm:
            continue
        s = _expand_prefixed(sm.group(1), prefixes)
        p = _expand_prefixed(sm.group(2), prefixes)
        o = _expand_literal_dt(sm.group(3), prefixes)
        mp = _expand_prefixed(sm.group(4), prefixes)
        mo = _expand_literal_dt(sm.group(5), prefixes)
        if slice_n is not None and crc(s.encode("utf-8")) >= threshold:
            continue
        bnode = _reifier_bnode(s, p, o)
        if bnode not in seen_reifiers:
            seen_reifiers.add(bnode)
            yield (f"{bnode} {RDF_REIFIES} <<( {s} {p} {o} )>> .\n", False)
        yield (f"{bnode} {mp} {mo} .\n", True)


def prepare_yago45_data(
    zip_path: Path,
    base_nt_zst: Path,
    rdf12_nt_zst: Path,
    sparkles_bin: str,
    triple_slice: str,
    workdir: Path,
    dry_run: bool,
) -> tuple[Path, Path]:
    if base_nt_zst.exists() and rdf12_nt_zst.exists() and not dry_run:
        common.log(f"reusing prepared YAGO 4.5 files ({base_nt_zst.name}, {rdf12_nt_zst.name})")
        return base_nt_zst, rdf12_nt_zst
    if dry_run:
        common.log(f"[dry-run] extract & normalize {zip_path.name} -> {base_nt_zst.name} (base N-Triples) + {rdf12_nt_zst.name} (RDF 1.2 triple terms)")
        return base_nt_zst, rdf12_nt_zst

    zstd = shutil.which("zstd") or "zstd"
    extract_dir = workdir / "tmp" / "yago45-unzip"
    extract_dir.mkdir(parents=True, exist_ok=True)
    base_nt_zst.parent.mkdir(parents=True, exist_ok=True)

    with zipfile.ZipFile(zip_path) as zf:
        zf.extractall(extract_dir)

    ttl_files = sorted(p for p in extract_dir.rglob("*.ttl") if p.is_file())
    ntx_files = sorted(p for p in extract_dir.rglob("*.ntx") if p.is_file())
    common.log(f"extracted YAGO 4.5: {len(ttl_files)} .ttl file(s), {len(ntx_files)} .ntx RDF-star file(s)")

    # 1. Base facts -> N-Triples (.nt.zst) via sparkles convert
    base_part = base_nt_zst.with_suffix(".zst.part")
    enc_base = subprocess.Popen([zstd, "-q", "-T0", "-f", "-o", str(base_part)], stdin=subprocess.PIPE)
    assert enc_base.stdin is not None
    slice_n = common.parse_scale_count(triple_slice) if triple_slice else None
    threshold = int(min(1.0, (slice_n / 200_000_000.0)) * (1 << 32)) if slice_n else (1 << 32)
    crc = zlib.crc32
    base_count = 0
    try:
        for tf in ttl_files:
            conv = subprocess.Popen([sparkles_bin, "convert", str(tf), "--output", "nt"], stdout=subprocess.PIPE)
            assert conv.stdout is not None
            for line in conv.stdout:
                if not line or line.startswith(b"#"):
                    continue
                if slice_n is not None:
                    end = line.find(b" ")
                    if end <= 0 or crc(line[:end]) >= threshold:
                        continue
                enc_base.stdin.write(line)
                base_count += 1
            conv.stdout.close()
            if conv.wait() != 0:
                common.die(f"sparkles convert failed on {tf.name}")
    finally:
        enc_base.stdin.close()
        if enc_base.wait() != 0:
            base_part.unlink(missing_ok=True)
            common.die("zstd failed while writing YAGO 4.5 base N-Triples")
    base_part.replace(base_nt_zst)

    # 2. RDF 1.2 meta-facts (.ntx -> canonical _:ym_<hash> rdf:reifies <<( s p o )>> . _:ym_<hash> mp mo .)
    rdf12_part = rdf12_nt_zst.with_suffix(".zst.part")
    enc_r12 = subprocess.Popen([zstd, "-q", "-T0", "-f", "-o", str(rdf12_part)], stdin=subprocess.PIPE)
    assert enc_r12.stdin is not None
    seen_reifiers: set[str] = set()
    meta_count = 0
    try:
        for nf in ntx_files:
            with nf.open("r", encoding="utf-8", errors="replace") as fh:
                for nt_line, is_qual in iter_ntx_reifications(
                    fh, seen_reifiers, slice_n=slice_n, threshold=threshold
                ):
                    enc_r12.stdin.write(nt_line.encode("utf-8"))
                    if is_qual:
                        meta_count += 1
    finally:
        enc_r12.stdin.close()
        if enc_r12.wait() != 0:
            rdf12_part.unlink(missing_ok=True)
            common.die("zstd failed while writing YAGO 4.5 RDF 1.2 file")
    rdf12_part.replace(rdf12_nt_zst)
    shutil.rmtree(extract_dir, ignore_errors=True)

    common.record_checksums(
        workdir,
        {
            str(base_nt_zst.relative_to(workdir)): common.sha256_file(base_nt_zst),
            str(rdf12_nt_zst.relative_to(workdir)): common.sha256_file(rdf12_nt_zst),
        },
    )
    common.log(f"prepared YAGO 4.5: {base_count:,} base triples, {meta_count:,} RDF 1.2 meta-facts")
    return base_nt_zst, rdf12_nt_zst


def materialize_queries(workdir: Path, query_mode: str, dry_run: bool) -> list[tuple[str, Path]]:
    qout_dir = workdir / "queries"
    selected: dict[str, str] = {}
    if query_mode in ("base", "both"):
        selected.update(BASE_QUERIES)
    if query_mode in ("rdf12", "both"):
        selected.update(SPARQL12_QUERIES)
    queries: list[tuple[str, Path]] = []
    for qname, body in selected.items():
        qpath = qout_dir / f"{qname}.rq"
        if not dry_run:
            qout_dir.mkdir(parents=True, exist_ok=True)
            qpath.write_text(body.lstrip())
        queries.append((qname, qpath))
    if dry_run:
        common.log(f"[dry-run] YAGO 4.5 queries ({query_mode}): {len(queries)} queries")
    return queries


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    scale = "tiny" if args.scale == "smoke" else args.scale
    if scale not in YAGO45_URLS:
        common.die(f"unsupported YAGO 4.5 scale {args.scale!r} (expected: tiny/smoke, full)", 2)
    scale_label = f"{scale}-{args.triple_slice}" if args.triple_slice else scale
    workdir = common.resolve_workdir("yago45", scale_label, args.workdir)
    zip_url = YAGO45_URLS[scale]
    zip_path = workdir / "download" / Path(zip_url).name
    base_nt = workdir / "data" / f"yago45-{scale_label}-base.nt.zst"
    rdf12_nt = workdir / "data" / f"yago45-{scale_label}-meta-rdf12.nt.zst"

    if args.dry_run:
        common.log(f"[dry-run] YAGO 4.5 scale={scale_label} query_mode={args.query_mode} (est_peak_disk≈{YAGO45_EST_GIB[scale]} GiB)")
        common.log(f"[dry-run] archive_url={zip_url}")

    if args.action == "clean":
        common.clean_workdir(workdir, scope=args.clean_scope, purge_results=args.purge_results, dry_run=args.dry_run)
        return 0
    if args.action == "verify":
        common.verify_workdir(workdir, dry_run=args.dry_run)
        return 0

    if args.action in ("fetch", "all"):
        digest = common.download_file(zip_url, zip_path, dry_run=args.dry_run)
        if not args.dry_run:
            common.record_checksums(workdir, {str(zip_path.relative_to(workdir)): digest})
        sp_bin = common.stage_sparkles_binary(args.sparkles, workdir) if not args.dry_run else args.sparkles
        prepare_yago45_data(zip_path, base_nt, rdf12_nt, sp_bin, args.triple_slice, workdir, dry_run=args.dry_run)
        materialize_queries(workdir, args.query_mode, dry_run=args.dry_run)

    if args.action in ("run", "all"):
        engines = common.parse_engines(args.engines)
        queries = materialize_queries(workdir, args.query_mode, dry_run=args.dry_run)
        # Load base N-Triples only in `base` mode (default, QLever 0.5.48 compatible).
        # In `rdf12` / `both` modes, W3C RDF 1.2 <<( )>> triple terms are unsupported by QLever 0.5.48,
        # so QLever is excluded and Sparkles runs alone against [base_nt, rdf12_nt].
        data_files = [base_nt] if args.query_mode == "base" else [base_nt, rdf12_nt]
        if args.query_mode in ("rdf12", "both") and "qlever" in engines:
            remaining = [e for e in engines if e != "qlever"]
            if not remaining:
                common.die(
                    "QLever 0.5.48 does not support W3C RDF 1.2 <<( )>> triple terms; "
                    "use `--query-mode base` for Sparkles vs QLever or `--engine sparkles` for RDF 1.2",
                    2,
                )
            common.log(
                f"note: QLever 0.5.48 does not support W3C RDF 1.2 <<( )>> triple terms; "
                f"running --query-mode {args.query_mode} on {','.join(remaining)} only "
                f"(use `--query-mode base` for head-to-head Sparkles vs QLever)"
            )
            args.engines = [",".join(remaining)]
        spec = common.SuiteRunSpec(
            suite="yago45",
            scale=scale_label,
            dataset_name="yago45",
            data_files=data_files,
            data_format="nt",
            data_license="CC-BY-SA-3.0 (YAGO 4.5, Télécom Paris / Max Planck Institute)",
            data_params=f"release=4.5.0.2 scale={scale_label} query_mode={args.query_mode}",
            queries=queries,
            qlever_settings={"num-triples-per-batch": 5_000_000, "ascii-prefixes-only": False},
            license_notes=["YAGO 4.5: CC-BY-SA-3.0 (https://yago-knowledge.org/downloads/yago-4-5)"],
        )
        common.run_benchmark_suite(spec, args, workdir)
        if args.action == "all":
            common.verify_workdir(workdir, dry_run=args.dry_run)
        if args.clean_after:
            common.clean_workdir(workdir, scope="all", purge_results=False, dry_run=args.dry_run)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
