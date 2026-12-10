#!/usr/bin/env python3
"""Refetchable OpenStreetMap RDF GeoSPARQL benchmark harness (Sparkles vs QLever).

Fetches official Geofabrik OpenStreetMap PBF extracts (from regional smoke extracts up to
country and continent scale) with MD5 + SHA-256 verification, converts them to RDF with
QLever's `osm2rdf` (native binary or Podman/Docker container) or streams QLever's prebuilt
`planet.osm.ttl.bz2` dump, builds Sparkles' spatial index (`sparkles geo-index`) and QLever's
geo-split index, and evaluates 14 GeoSPARQL spatial-join + BGP queries.
"""

from __future__ import annotations

import argparse
import os
import re
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import common  # noqa: E402

GEOFABRIK_BASE = "https://download.geofabrik.de"
PREBUILT_PLANET_URL = "https://osm2rdf.cs.uni-freiburg.de/ttl/planet.osm.ttl.bz2"
OSM2RDF_REPO_URL = "https://github.com/ad-freiburg/osm2rdf"
OSM2RDF_DEFAULT_IMAGE = os.environ.get("OSM2RDF_IMAGE", "ghcr.io/ad-freiburg/osm2rdf:latest")

REGIONS: dict[str, dict[str, object]] = {
    "liechtenstein": {
        "pbf_url": f"{GEOFABRIK_BASE}/europe/liechtenstein-latest.osm.pbf",
        "md5_url": f"{GEOFABRIK_BASE}/europe/liechtenstein-latest.osm.pbf.md5",
        "est_gib": 0.6,
        "center_lon": 9.5215,
        "center_lat": 47.1410,
        "bbox_wkt": "POLYGON((9.47 47.05, 9.64 47.05, 9.64 47.27, 9.47 47.27, 9.47 47.05))",
        "city_name": "Vaduz",
    },
    "luxembourg": {
        "pbf_url": f"{GEOFABRIK_BASE}/europe/luxembourg-latest.osm.pbf",
        "md5_url": f"{GEOFABRIK_BASE}/europe/luxembourg-latest.osm.pbf.md5",
        "est_gib": 4.0,
        "center_lon": 6.1319,
        "center_lat": 49.6116,
        "bbox_wkt": "POLYGON((6.05 49.55, 6.25 49.55, 6.25 49.68, 6.05 49.68, 6.05 49.55))",
        "city_name": "Luxembourg",
    },
    "switzerland": {
        "pbf_url": f"{GEOFABRIK_BASE}/europe/switzerland-latest.osm.pbf",
        "md5_url": f"{GEOFABRIK_BASE}/europe/switzerland-latest.osm.pbf.md5",
        "est_gib": 28.0,
        "center_lon": 8.5417,
        "center_lat": 47.3769,
        "bbox_wkt": "POLYGON((8.45 47.32, 8.63 47.32, 8.63 47.44, 8.45 47.44, 8.45 47.32))",
        "city_name": "Zürich",
    },
    "baden-wuerttemberg": {
        "pbf_url": f"{GEOFABRIK_BASE}/europe/germany/baden-wuerttemberg-latest.osm.pbf",
        "md5_url": f"{GEOFABRIK_BASE}/europe/germany/baden-wuerttemberg-latest.osm.pbf.md5",
        "est_gib": 32.0,
        "center_lon": 7.8421,
        "center_lat": 47.9990,
        "bbox_wkt": "POLYGON((7.75 47.94, 7.95 47.94, 7.95 48.06, 7.75 48.06, 7.75 47.94))",
        "city_name": "Freiburg im Breisgau",
    },
    "germany": {
        "pbf_url": f"{GEOFABRIK_BASE}/europe/germany-latest.osm.pbf",
        "md5_url": f"{GEOFABRIK_BASE}/europe/germany-latest.osm.pbf.md5",
        "est_gib": 165.0,
        "center_lon": 13.4050,
        "center_lat": 52.5200,
        "bbox_wkt": "POLYGON((13.25 52.45, 13.55 52.45, 13.55 52.58, 13.25 52.58, 13.25 52.45))",
        "city_name": "Berlin",
    },
    "europe": {
        "pbf_url": f"{GEOFABRIK_BASE}/europe-latest.osm.pbf",
        "md5_url": f"{GEOFABRIK_BASE}/europe-latest.osm.pbf.md5",
        "est_gib": 650.0,
        "center_lon": 2.3522,
        "center_lat": 48.8566,
        "bbox_wkt": "POLYGON((2.22 48.81, 2.47 48.81, 2.47 48.91, 2.22 48.91, 2.22 48.81))",
        "city_name": "Paris",
    },
    "prebuilt-planet": {
        "pbf_url": PREBUILT_PLANET_URL,
        "md5_url": None,
        "est_gib": 1200.0,
        "center_lon": 7.8421,
        "center_lat": 47.9990,
        "bbox_wkt": "POLYGON((7.75 47.94, 7.95 47.94, 7.95 48.06, 7.75 48.06, 7.75 47.94))",
        "city_name": "Freiburg im Breisgau",
    },
}

OSM_PREFIXES = """PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
PREFIX uom: <http://www.opengis.net/def/uom/OGC/1.0/>
PREFIX ogc: <http://www.opengis.net/rdf#>
PREFIX osmkey: <https://www.openstreetmap.org/wiki/Key:>
PREFIX osmrel: <https://www.openstreetmap.org/relation/>
PREFIX osmnode: <https://www.openstreetmap.org/node/>
PREFIX osmway: <https://www.openstreetmap.org/way/>
PREFIX osm2rdf: <https://osm2rdf.cs.uni-freiburg.de/rdf#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
"""

# 14 GeoSPARQL spatial-join + OSM BGP queries parameterized by region bbox / center / city
OSM_QUERIES: dict[str, str] = {
    "osm-q01-amenity-counts": OSM_PREFIXES + """
SELECT ?amenity (COUNT(?x) AS ?count)
WHERE { ?x osmkey:amenity ?amenity . }
GROUP BY ?amenity
ORDER BY DESC(?count) ASC(?amenity)
LIMIT 50
""",
    "osm-q02-highway-types": OSM_PREFIXES + """
SELECT ?hw (COUNT(?w) AS ?count)
WHERE { ?w osmkey:highway ?hw . }
GROUP BY ?hw
ORDER BY DESC(?count) ASC(?hw)
LIMIT 50
""",
    "osm-q03-named-buildings-wkt": OSM_PREFIXES + """
SELECT ?b ?name ?wkt
WHERE {
  ?b osmkey:building ?bt ;
     osmkey:name ?name ;
     geo:hasGeometry/geo:asWKT ?wkt .
}
ORDER BY ASC(?name) ASC(?b)
LIMIT 200
""",
    "osm-q04-bbox-amenities": OSM_PREFIXES + """
SELECT ?x ?name ?amenity
WHERE {
  ?x osmkey:amenity ?amenity ;
     geo:hasGeometry/geo:asWKT ?wkt .
  OPTIONAL { ?x osmkey:name ?name . }
  FILTER(geof:sfIntersects(?wkt, "{bbox_wkt}"^^geo:wktLiteral))
}
ORDER BY ASC(?amenity) ASC(?x)
LIMIT 500
""",
    "osm-q05-radius-restaurants": OSM_PREFIXES + """
SELECT ?x ?name ?dist
WHERE {
  ?x osmkey:amenity "restaurant" ;
     osmkey:name ?name ;
     geo:hasGeometry/geo:asWKT ?wkt .
  BIND(geof:distance(?wkt, "POINT({center_lon} {center_lat})"^^geo:wktLiteral, uom:metre) AS ?dist)
  FILTER(?dist <= 2000)
}
ORDER BY ASC(?dist) ASC(?name)
LIMIT 100
""",
    "osm-q06-radius-hospitals-pharmacies": OSM_PREFIXES + """
SELECT ?x ?type ?name ?dist
WHERE {
  { ?x osmkey:amenity "hospital" . BIND("hospital" AS ?type) }
  UNION
  { ?x osmkey:amenity "pharmacy" . BIND("pharmacy" AS ?type) }
  ?x geo:hasGeometry/geo:asWKT ?wkt .
  OPTIONAL { ?x osmkey:name ?name . }
  BIND(geof:distance(?wkt, "POINT({center_lon} {center_lat})"^^geo:wktLiteral, uom:metre) AS ?dist)
  FILTER(?dist <= 5000)
}
ORDER BY ASC(?dist) ASC(?x)
LIMIT 200
""",
    "osm-q07-spatial-join-schools-parks": OSM_PREFIXES + """
SELECT ?school ?schoolName ?park ?parkName
WHERE {
  ?school osmkey:amenity "school" ;
          osmkey:name ?schoolName ;
          geo:hasGeometry/geo:asWKT ?swkt .
  ?park osmkey:leisure "park" ;
        osmkey:name ?parkName ;
        geo:hasGeometry/geo:asWKT ?pwkt .
  FILTER(geof:sfIntersects(?swkt, "{bbox_wkt}"^^geo:wktLiteral))
  FILTER(geof:sfIntersects(?pwkt, "{bbox_wkt}"^^geo:wktLiteral))
  FILTER(geof:distance(?swkt, ?pwkt, uom:metre) <= 500)
}
ORDER BY ASC(?schoolName) ASC(?parkName)
LIMIT 100
""",
    "osm-q08-within-city-boundary": OSM_PREFIXES + """
SELECT ?x ?amenity ?name
WHERE {
  ?city osmkey:boundary "administrative" ;
        osmkey:name "{city_name}" ;
        geo:hasGeometry/geo:asWKT ?cityGeom .
  ?x osmkey:amenity ?amenity ;
     geo:hasGeometry/geo:asWKT ?geom .
  OPTIONAL { ?x osmkey:name ?name . }
  FILTER(geof:sfWithin(?geom, ?cityGeom))
}
ORDER BY ASC(?amenity) ASC(?x)
LIMIT 300
""",
    "osm-q09-de9im-contains-cafes": OSM_PREFIXES + """
SELECT ?areaName (COUNT(DISTINCT ?cafe) AS ?cafes)
WHERE {
  ?area osmkey:boundary "administrative" ;
        osmkey:name ?areaName .
  ?cafe osmkey:amenity "cafe" ;
        ogc:sfWithin ?area .
}
GROUP BY ?areaName
ORDER BY DESC(?cafes) ASC(?areaName)
LIMIT 50
""",
    "osm-q10-highway-bbox-intersect": OSM_PREFIXES + """
SELECT ?hw (COUNT(DISTINCT ?road) AS ?roads)
WHERE {
  ?road osmkey:highway ?hw ;
        geo:hasGeometry/geo:asWKT ?wkt .
  FILTER(geof:sfIntersects(?wkt, "{bbox_wkt}"^^geo:wktLiteral))
}
GROUP BY ?hw
ORDER BY DESC(?roads) ASC(?hw)
LIMIT 30
""",
    "osm-q11-public-transport-near-rail": OSM_PREFIXES + """
SELECT ?station ?stationName (COUNT(DISTINCT ?stop) AS ?nearbyStops)
WHERE {
  ?station osmkey:railway "station" ;
           osmkey:name ?stationName ;
           geo:hasGeometry/geo:asWKT ?stWkt .
  ?stop osmkey:highway "bus_stop" ;
        geo:hasGeometry/geo:asWKT ?bsWkt .
  FILTER(geof:sfIntersects(?stWkt, "{bbox_wkt}"^^geo:wktLiteral))
  FILTER(geof:distance(?stWkt, ?bsWkt, uom:metre) <= 300)
}
GROUP BY ?station ?stationName
ORDER BY DESC(?nearbyStops) ASC(?stationName)
LIMIT 50
""",
    "osm-q12-landuse-buildings-join": OSM_PREFIXES + """
SELECT ?landuse (COUNT(DISTINCT ?b) AS ?buildings)
WHERE {
  ?area osmkey:landuse ?landuse .
  ?b osmkey:building ?bt ;
     ogc:sfWithin ?area .
}
GROUP BY ?landuse
ORDER BY DESC(?buildings) ASC(?landuse)
LIMIT 30
""",
    "osm-q13-natural-water-names": OSM_PREFIXES + """
SELECT ?w ?name ?wkt
WHERE {
  { ?w osmkey:natural "water" . }
  UNION
  { ?w osmkey:waterway "river" . }
  ?w osmkey:name ?name ;
     geo:hasGeometry/geo:asWKT ?wkt .
  FILTER(geof:sfIntersects(?wkt, "{bbox_wkt}"^^geo:wktLiteral))
}
ORDER BY ASC(?name) ASC(?w)
LIMIT 200
""",
    "osm-q14-multi-tag-tourism-geom": OSM_PREFIXES + """
SELECT ?t ?kind ?name ?addr ?wkt
WHERE {
  ?t osmkey:tourism ?kind ;
     osmkey:name ?name ;
     geo:hasGeometry/geo:asWKT ?wkt .
  OPTIONAL { ?t osmkey:addr:city ?addr . }
  FILTER(geof:sfIntersects(?wkt, "{bbox_wkt}"^^geo:wktLiteral))
}
ORDER BY ASC(?kind) ASC(?name)
LIMIT 200
""",
}


def all_urls() -> list[str]:
    return [
        str(REGIONS["liechtenstein"]["pbf_url"]),
        str(REGIONS["liechtenstein"]["md5_url"]),
        str(REGIONS["luxembourg"]["pbf_url"]),
        str(REGIONS["switzerland"]["pbf_url"]),
        str(REGIONS["baden-wuerttemberg"]["pbf_url"]),
        str(REGIONS["germany"]["pbf_url"]),
        str(REGIONS["europe"]["pbf_url"]),
        PREBUILT_PLANET_URL,
        OSM2RDF_REPO_URL,
    ]


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="osm_rdf.py",
        description="OpenStreetMap RDF GeoSPARQL benchmark harness (Sparkles vs QLever + reference hooks).",
    )
    common.add_common_args(p, suite="osm-rdf", default_scale="switzerland")
    p.add_argument(
        "--region",
        default=None,
        choices=tuple(REGIONS.keys()),
        help="OSM extract region (alias for --scale; default: switzerland; smoke -> liechtenstein)",
    )
    p.add_argument(
        "--osm2rdf",
        default=os.environ.get("OSM2RDF", ""),
        help="path to native osm2rdf binary (falls back to PATH, then podman/docker image)",
    )
    p.add_argument(
        "--osm2rdf-image",
        default=OSM2RDF_DEFAULT_IMAGE,
        help=f"container image for osm2rdf when native binary is absent (default: {OSM2RDF_DEFAULT_IMAGE})",
    )
    p.add_argument(
        "--prebuilt-ttl",
        default="",
        help="path to an existing prebuilt OSM .ttl / .ttl.zst / .nt.zst file (skips PBF download & osm2rdf)",
    )
    p.add_argument(
        "--stream-triples",
        type=int,
        default=0,
        help="optional triple cap when streaming prebuilt-planet (0 = full)",
    )
    return p


def resolve_region(args: argparse.Namespace) -> str:
    reg = args.region or args.scale
    if reg == "smoke":
        reg = "liechtenstein"
    if reg not in REGIONS:
        common.die(f"unsupported OSM region {reg!r} (expected: smoke, {', '.join(REGIONS)})", 2)
    return reg


def parse_geofabrik_md5(md5_file: Path) -> str | None:
    if not md5_file.exists():
        return None
    parts = md5_file.read_text().strip().split()
    return parts[0] if parts and re.fullmatch(r"[0-9a-fA-F]{32}", parts[0]) else None


def convert_pbf_to_rdf(pbf_path: Path, out_ttl_zst: Path, osm2rdf_bin: str, image: str, workdir: Path, dry_run: bool) -> Path:
    if out_ttl_zst.exists() and not dry_run:
        common.log(f"reusing converted OSM RDF {out_ttl_zst.name}")
        return out_ttl_zst

    native = osm2rdf_bin or shutil.which("osm2rdf")
    runtime = shutil.which("podman") or shutil.which("docker")
    cache_dir = workdir / "tmp" / "osm2rdf-cache"
    raw_ttl_gz = workdir / "data" / (pbf_path.stem.replace(".osm", "") + ".ttl.gz")

    if native:
        conv_cmd = [
            native,
            str(pbf_path),
            "-o",
            str(raw_ttl_gz.with_suffix("")),
            "--output-compression",
            "gz",
            "--cache",
            str(cache_dir),
            "--iri-prefix-for-untagged-nodes",
            "http://www.openstreetmap.org/node/",
        ]
    elif runtime:
        conv_cmd = [
            runtime,
            "run",
            "--rm",
            "-v",
            f"{workdir}:/work",
            image,
            f"/work/{pbf_path.relative_to(workdir)}",
            "-o",
            f"/work/{raw_ttl_gz.with_suffix('').relative_to(workdir)}",
            "--output-compression",
            "gz",
            "--cache",
            "/work/tmp/osm2rdf-cache",
            "--iri-prefix-for-untagged-nodes",
            "http://www.openstreetmap.org/node/",
        ]
    else:
        conv_cmd = ["osm2rdf", str(pbf_path), "-o", str(raw_ttl_gz.with_suffix("")), "--output-compression", "gz"]

    zstd = shutil.which("zstd") or "zstd"
    if dry_run:
        common.log(f"[dry-run] convert PBF -> RDF via osm2rdf: {shlex.join(conv_cmd)}")
        common.log(f"[dry-run] recompress {raw_ttl_gz.name} -> {out_ttl_zst.name} via {zstd}")
        return out_ttl_zst

    if not native and not runtime:
        common.die(
            f"osm2rdf binary not found and neither podman nor docker is available; "
            f"install osm2rdf ({OSM2RDF_REPO_URL}) or pass --prebuilt-ttl"
        )
    cache_dir.mkdir(parents=True, exist_ok=True)
    out_ttl_zst.parent.mkdir(parents=True, exist_ok=True)
    common.log(f"running osm2rdf: {shlex.join(conv_cmd)}")
    subprocess.run(conv_cmd, check=True)
    part = out_ttl_zst.with_suffix(".zst.part")
    subprocess.run(
        ["bash", "-euo", "pipefail", "-c", f"gzip -dc {shlex.quote(str(raw_ttl_gz))} | {shlex.quote(zstd)} -q -T0 -f -o {shlex.quote(str(part))}"],
        check=True,
    )
    part.replace(out_ttl_zst)
    raw_ttl_gz.unlink(missing_ok=True)
    digest = common.sha256_file(out_ttl_zst)
    common.record_checksums(workdir, {str(out_ttl_zst.relative_to(workdir)): digest})
    common.log(f"converted OSM RDF -> {out_ttl_zst.name} (sha256={digest[:16]}...)")
    return out_ttl_zst


def render_query(tmpl: str, region: str) -> str:
    """Substitute region placeholders without invoking str.format() on literal SPARQL braces."""
    cfg = REGIONS[region]
    rendered = tmpl
    for key in ("bbox_wkt", "center_lon", "center_lat", "city_name"):
        rendered = rendered.replace("{" + key + "}", str(cfg[key]))
    return rendered.lstrip()


def materialize_queries(workdir: Path, region: str, dry_run: bool) -> list[tuple[str, Path]]:
    qout_dir = workdir / "queries"
    queries: list[tuple[str, Path]] = []
    for qname, tmpl in OSM_QUERIES.items():
        qpath = qout_dir / f"{qname}.rq"
        if not dry_run:
            qout_dir.mkdir(parents=True, exist_ok=True)
            qpath.write_text(render_query(tmpl, region))
        queries.append((qname, qpath))
    if dry_run:
        common.log(f"[dry-run] OSM GeoSPARQL queries ({region}): {len(queries)} queries")
    return queries


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    region = resolve_region(args)
    cfg = REGIONS[region]
    workdir = common.resolve_workdir("osm-rdf", region, args.workdir)
    ttl_zst = Path(args.prebuilt_ttl).resolve() if args.prebuilt_ttl else (workdir / "data" / f"osm-{region}.ttl.zst")

    if args.dry_run:
        common.log(f"[dry-run] OSM RDF GeoSPARQL region={region} (est_peak_disk≈{cfg['est_gib']} GiB)")
        common.log(f"[dry-run] source_url={cfg['pbf_url']}")
        if cfg["md5_url"]:
            common.log(f"[dry-run] md5_url={cfg['md5_url']}")
        common.log(f"[dry-run] Sparkles spatial indexing: `sparkles load --lenient` + `sparkles geo-index`")

    if args.action == "clean":
        common.clean_workdir(workdir, scope=args.clean_scope, purge_results=args.purge_results, dry_run=args.dry_run)
        return 0
    if args.action == "verify":
        common.verify_workdir(workdir, dry_run=args.dry_run)
        return 0

    if args.action in ("fetch", "all"):
        if args.prebuilt_ttl:
            common.log(f"using prebuilt OSM RDF file: {ttl_zst}")
        elif region == "prebuilt-planet":
            if args.dry_run:
                common.log(f"[dry-run] stream {PREBUILT_PLANET_URL} (cap={args.stream_triples or 'full'}) -> {ttl_zst}")
            else:
                dl = workdir / "download" / "planet.osm.ttl.bz2"
                digest = common.download_file(PREBUILT_PLANET_URL, dl, dry_run=False)
                common.record_checksums(workdir, {str(dl.relative_to(workdir)): digest})
                bzip = shutil.which("lbzip2") or shutil.which("bzip2") or "bzip2"
                zstd = shutil.which("zstd") or "zstd"
                ttl_zst.parent.mkdir(parents=True, exist_ok=True)
                subprocess.run(
                    ["bash", "-euo", "pipefail", "-c", f"{shlex.quote(bzip)} -dc {shlex.quote(str(dl))} | {shlex.quote(zstd)} -q -T0 -f -o {shlex.quote(str(ttl_zst))}"],
                    check=True,
                )
        else:
            pbf_path = workdir / "download" / f"{region}-latest.osm.pbf"
            expected_md5: str | None = None
            if cfg["md5_url"]:
                md5_path = workdir / "download" / f"{region}-latest.osm.pbf.md5"
                common.download_file(str(cfg["md5_url"]), md5_path, dry_run=args.dry_run)
                if not args.dry_run:
                    expected_md5 = parse_geofabrik_md5(md5_path)
            digest = common.download_file(str(cfg["pbf_url"]), pbf_path, expected_md5=expected_md5, dry_run=args.dry_run)
            if not args.dry_run:
                common.record_checksums(workdir, {str(pbf_path.relative_to(workdir)): digest})
            convert_pbf_to_rdf(pbf_path, ttl_zst, args.osm2rdf, args.osm2rdf_image, workdir, dry_run=args.dry_run)
        materialize_queries(workdir, region, dry_run=args.dry_run)

    if args.action in ("run", "all"):
        queries = materialize_queries(workdir, region, dry_run=args.dry_run)
        fmt = "nt" if ttl_zst.name.endswith((".nt", ".nt.zst")) else "ttl"
        spec = common.SuiteRunSpec(
            suite="osm-rdf",
            scale=region,
            dataset_name=f"osm_{region.replace('-', '_')}",
            data_files=[ttl_zst],
            data_format=fmt,
            data_license="ODbL-1.0 (OpenStreetMap Contributors)",
            data_params=f"region={region}",
            queries=queries,
            sparkles_geo_index=True,
            qlever_settings={"num-triples-per-batch": 10_000_000},
            license_notes=["OpenStreetMap data: ODbL-1.0; osm2rdf: Apache-2.0"],
        )
        common.run_benchmark_suite(spec, args, workdir)
        if args.action == "all":
            common.verify_workdir(workdir, dry_run=args.dry_run)
        if args.clean_after:
            common.clean_workdir(workdir, scope="all", purge_results=False, dry_run=args.dry_run)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
