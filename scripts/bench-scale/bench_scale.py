#!/usr/bin/env python3
"""Unified CLI dispatcher and sequential runner for the 6 massive-scale benchmark suites.

Suites:
  wdbench        Wikidata Truthy + WDBench (single_bgps, multiple_bgps, opts, paths, c2rpqs, navigational)
  ldbc-snb       LDBC SNB RDF Interactive & BI (SF 1 / 10 / 100 / 300)
  uniprot        UniProt Swiss-Prot + TrEMBL named-graph N-Quads + SIB query catalog
  osm-rdf        OpenStreetMap RDF GeoSPARQL (Geofabrik PBF + osm2rdf / prebuilt planet)
  yago45         YAGO 4.5 Full + RDF-star / SPARQL 1.2 triple-term & qualifier queries
  scale-classic  WatDiv, BSBM (Explore & BI), and SP2Bench scaling wrapper (10M -> 100M -> 1B)

Helper commands:
  check-urls     Run lightweight HTTP HEAD checks on every upstream URL across all 6 suites.
  sequential     Run all 6 suites sequentially in the storage-safe atlas order (with --clean-after).
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_scale_common as common  # noqa: E402
import ldbc_snb  # noqa: E402
import osm_rdf  # noqa: E402
import scale_classic  # noqa: E402
import uniprot  # noqa: E402
import wdbench  # noqa: E402
import yago45  # noqa: E402

SUITES = {
    "wdbench": wdbench,
    "ldbc-snb": ldbc_snb,
    "uniprot": uniprot,
    "osm-rdf": osm_rdf,
    "yago45": yago45,
    "scale-classic": scale_classic,
}

# Storage-safe sequential order for atlas (smallest peak footprint first, clean between runs)
ATLAS_TIER1_SEQUENCE: list[tuple[str, list[str]]] = [
    ("osm-rdf", ["all", "--region", "switzerland"]),
    ("yago45", ["all", "--scale", "full", "--query-mode", "base"]),
    ("ldbc-snb", ["all", "--sf", "10"]),
    ("wdbench", ["all", "--slice", "100m"]),
    ("uniprot", ["all", "--scale", "swissprot"]),
    ("scale-classic", ["all", "--suite", "all", "--scales", "10m,100m"]),
]

ATLAS_SMOKE_SEQUENCE: list[tuple[str, list[str]]] = [
    ("osm-rdf", ["all", "--region", "liechtenstein"]),
    ("yago45", ["all", "--scale", "tiny", "--query-mode", "base"]),
    ("ldbc-snb", ["all", "--sf", "1", "--max-rows-per-table", "5000"]),
    ("wdbench", ["all", "--slice", "smoke", "--max-per-set", "10"]),
    ("uniprot", ["all", "--scale", "smoke", "--sib-queries", "5"]),
    ("scale-classic", ["all", "--suite", "watdiv,sp2b", "--scales", "smoke"]),
]


def cmd_check_urls(as_json: bool) -> int:
    results = []
    seen: set[str] = set()
    failures = 0
    for suite_name, mod in SUITES.items():
        for url in mod.all_urls():
            if url in seen:
                continue
            seen.add(url)
            info = common.head_check_url(url)
            info["suite"] = suite_name
            results.append(info)
            if not info["ok"]:
                failures += 1
            if not as_json:
                size_str = f"{info['content_length'] / (1 << 20):.1f} MiB" if info.get("content_length") else "unknown"
                status = info.get("status")
                tag = "OK" if info["ok"] else "FAIL"
                print(f"[{tag}] ({suite_name}) HTTP {status} [{size_str}] {url}")
    if as_json:
        print(json.dumps(results, indent=2))
    else:
        print(f"\nChecked {len(results)} unique upstream URLs: {len(results) - failures} OK, {failures} failed.")
    return 1 if failures else 0


def cmd_sequential(args: argparse.Namespace) -> int:
    seq = ATLAS_SMOKE_SEQUENCE if args.profile == "smoke" else ATLAS_TIER1_SEQUENCE
    extra = ["--engine", args.engines]
    if args.dry_run:
        extra.append("--dry-run")
    if not args.keep_data:
        extra.append("--clean-after")
    if args.server_mem_max is not None:
        extra += ["--server-mem-max", args.server_mem_max]
    if args.client_cpu:
        extra += ["--client-cpu", args.client_cpu]
    if args.sparkles:
        extra += ["--sparkles", args.sparkles]

    for suite_name, base_argv in seq:
        common.log(f"=== sequential stage: {suite_name} ({' '.join(base_argv)}) ===")
        rc = SUITES[suite_name].main([*base_argv, *extra])
        if rc != 0:
            common.die(f"sequential stage {suite_name} failed with exit {rc}", rc)
    return 0


def main(argv: list[str] | None = None) -> int:
    args_list = sys.argv[1:] if argv is None else argv
    if args_list and args_list[0] in SUITES:
        return SUITES[args_list[0]].main(args_list[1:])

    parser = argparse.ArgumentParser(
        prog="bench_scale.py",
        description="Massive-scale Sparkles vs QLever benchmark suite dispatcher.",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_urls = sub.add_parser("check-urls", help="verify all upstream dataset and query URLs with lightweight HTTP HEAD requests")
    p_urls.add_argument("--json", action="store_true", help="emit JSON output")

    p_seq = sub.add_parser("sequential", help="run all 6 suites sequentially in storage-safe atlas order")
    p_seq.add_argument("--profile", default="tier1", choices=("smoke", "tier1"), help="smoke (Boat/dev) or tier1 (atlas 67 GiB budget)")
    p_seq.add_argument("--engine", "--engines", dest="engines", default="sparkles,qlever", help="engines to run (default: sparkles,qlever)")
    p_seq.add_argument("--dry-run", action="store_true", help="print sequential plan without executing")
    p_seq.add_argument("--keep-data", action="store_true", help="do not pass --clean-after between suites")
    p_seq.add_argument(
        "--server-mem-max",
        default=None,
        help="systemd MemoryMax cap (default: preserve inherited SERVER_MEM_MAX env var)",
    )
    p_seq.add_argument("--client-cpu", default="", help="taskset CPU pinning for hyperfine")
    p_seq.add_argument("--sparkles", default="", help="path to sparkles release binary")

    for name in SUITES:
        sub.add_parser(name, help=f"delegate directly to {name}.py (pass --help after suite name for full options)")

    parsed = parser.parse_args(args_list)
    if parsed.command == "check-urls":
        return cmd_check_urls(parsed.json)
    if parsed.command == "sequential":
        return cmd_sequential(parsed)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
