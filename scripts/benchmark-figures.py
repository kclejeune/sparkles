"""Render the category charts from selected manual report rows."""

import argparse
import re
from html import escape
from pathlib import Path

DOCS = Path(__file__).resolve().parents[1] / "docs"


def row(workload, key, header):
    source = DOCS / "benchmarks" / workload / "RESULTS.md"
    rows = []
    selected = False
    for line in source.read_text().splitlines():
        if line.startswith("|"):
            cells = [cell.strip().strip("*`") for cell in line.strip("|").split("|")]
            if cells == header:
                selected = True
            elif selected and cells[0] == key and len(cells) == len(header):
                rows.append(cells)
        else:
            selected = False
    if len(rows) != 1:
        raise ValueError(f"Expected one {key} row in {source}, got {len(rows)}")
    return rows[0]


def render(title, unit, series):
    points = []
    for label, raw in series:
        number = re.match(r"[0-9]+(?:[.][0-9]+)?", raw.replace(",", ""))
        if not number:
            raise ValueError(raw)
        points.append((label, number.group()))
    points.sort(key=lambda point: float(point[1]))
    height = 68 + 44 * len(points)
    high = float(points[-1][1])
    lines = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 520 {height}" role="img">',
        f'<title>{escape(title)} in {unit}. Lower is better.</title>',
        '<style>text{font:17px system-ui,sans-serif;fill:#192e42}.value{font-weight:650;font-variant-numeric:tabular-nums}</style>',
        '<rect width="100%" height="100%" rx="14" fill="#f4f7fa"/>',
        f'<text x="18" y="31" class="value">{escape(title)}</text>',
        f'<text x="502" y="31" text-anchor="end">{unit} ↓</text>',
    ]
    for i, (label, number) in enumerate(points):
        y = 54 + 44 * i
        color = "#007469" if label.startswith("Sparkles") else "#526b91"
        lines.extend([
            f'<text x="18" y="{y + 17}">{escape(label)}</text>',
            f'<rect x="160" y="{y}" width="252" height="22" rx="3" fill="#e1e8f0"/>',
            f'<rect x="160" y="{y}" width="{252 * float(number) / high:.2f}" height="22" rx="3" fill="{color}"/>',
            f'<text x="502" y="{y + 17}" class="value" text-anchor="end">{number}</text>',
        ])
    return "\n".join([*lines, "</svg>", ""])


def figures():
    times = row("watdiv", "all templates",
        "category|templates|sparkles (ms)|jena-fuseki (ms)|qlever (ms)|fluree (ms)|oxigraph (ms)".split("|"))
    yield "queries", render("WatDiv · geometric mean", "ms", zip(
        ["Sparkles", "Fuseki", "QLever", "Fluree", "Oxigraph"], times[2:], strict=True))
    load = row("loading", "10.5M triples, time",
        "Load|sparkles|jena (tdb2.tdbloader)|qlever|fluree|oxigraph".split("|"))
    yield "storage", render("Bulk load · 10.5M triples", "s", zip(
        ["Sparkles", "TDB2", "QLever", "Fluree", "Oxigraph"], load[1:], strict=True))
    search = row("full-text", "rare-top10",
        "query|sparkles 1.05M|jena-fuseki 1.05M|qlever 1.05M|sparkles 10.5M|jena-fuseki 10.5M|qlever 10.5M".split("|"))
    yield "search", render("Rare term · first ten hits", "ms", zip(
        ["Sparkles", "Fuseki", "QLever"], search[4:], strict=True))
    jvm = row("bindings", "star-lookup",
        "Case, ms|Sparkles on disk|Sparkles in memory|TDB2|TIM".split("|"))
    yield "applications", render("Jena · single star lookup", "ms", zip(
        ["Sparkles disk", "Sparkles RAM", "TDB2", "Jena RAM"], jvm[1:], strict=True))
    go = row("el-classification", "GO 2026-07-26",
        "Ontology|Classes|Threads|Classifier|Peak RSS|ELK|ELK peak RSS|ELK time over the classifier's".split("|"))
    if go[2] != "1":
        raise ValueError("Expected the single-thread GO run")
    yield "ontologies", render("Gene Ontology · one thread", "ms",
                               [("Sparkles", go[3]), ("ELK 0.6.0", go[5])])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    for name, svg in figures():
        target = DOCS / "images" / f"benchmark-{name}.svg"
        if args.check:
            if target.read_text() != svg:
                raise SystemExit(f"Regenerate {target} with python3 scripts/benchmark-figures.py")
        else:
            target.write_text(svg)
