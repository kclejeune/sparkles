#!/usr/bin/env python3
"""Check local Markdown links and anchors on the public documentation entry pages.

This deliberately checks only inline links on these pages. It skips fenced examples and
external URLs. The source-path check covers a wider set of documents separately.
"""

from collections import Counter
from pathlib import Path
import re
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parent.parent
PAGES = (
    'README.md',
    'docs/README.md',
    'docs/get-started/README.md',
    'docs/get-started/why-sparkles.md',
    'docs/get-started/install.md',
    'docs/get-started/quick-start.md',
    'docs/get-started/migration/README.md',
    'docs/get-started/migration/fuseki-and-jena.md',
    'docs/get-started/migration/qlever-and-oxigraph.md',
    'docs/get-started/migration/blazegraph-and-graphdb.md',
    'docs/get-started/migration/stardog.md',
    'docs/get-started/migration/property-graphs.md',
    'docs/features/README.md',
    'docs/features/ui-tour.md',
    'docs/features/ui-query-and-explore.md',
    'docs/features/ui-ontology-workbench.md',
    'docs/features/ui-datasets-and-admin.md',
    'docs/features/storage-and-loading.md',
    'docs/features/versions-and-branches.md',
    'docs/features/sparql-and-execution.md',
    'docs/features/incremental-views.md',
    'docs/features/search-and-spatial.md',
    'docs/features/paths-and-graph-algorithms.md',
    'docs/features/reasoning-and-rules.md',
    'docs/features/owl-classification.md',
    'docs/features/validation-and-guards.md',
    'docs/features/mcp-and-ask.md',
    'docs/features/agent-memory-and-graphrag.md',
    'docs/features/cli-and-formatting.md',
    'docs/features/editor-integration.md',
    'docs/deploy/README.md',
    'docs/deploy/choose-a-deployment.md',
    'docs/deploy/configure.md',
    'docs/deploy/access-control.md',
    'docs/deploy/backup-and-replication.md',
    'docs/deploy/monitoring-and-upgrades.md',
    'docs/reference/README.md',
    'docs/reference/cli.md',
    'docs/reference/http-api.md',
    'docs/reference/configuration.md',
    'docs/reference/limits.md',
    'docs/reference/libraries/README.md',
    'docs/reference/libraries/rust.md',
    'docs/reference/libraries/python.md',
    'docs/reference/libraries/node.md',
    'docs/reference/libraries/jvm.md',
    'docs/reference/architecture/overview.md',
    'docs/reference/architecture/storage-engine.md',
    'docs/reference/architecture/query-engine.md',
    'docs/reference/architecture/reasoning-engine.md',
    'docs/reference/architecture/correctness.md',
    'docs/FEATURES.md',
    'docs/CAPABILITIES.md',
    'docs/BENCHMARKS.md',
    'docs/COMPARISON.md',
    'docs/ROADMAP.md',
    'docs/ROADMAP-DETAILS.md',
    'docs/learn/README.md',
    'docs/learn/rdf-graphs.md',
    'docs/learn/statements-and-provenance.md',
    'docs/learn/sparql.md',
    'docs/learn/vocabularies-and-ontologies.md',
    'docs/learn/logic-foundations.md',
    'docs/learn/reasoning-and-proofs.md',
    'docs/learn/validation-and-shapes.md',
    'docs/learn/ontology-alignment.md',
    'docs/learn/use-cases/README.md',
    'docs/learn/use-cases/agent-memory.md',
    'docs/learn/use-cases/software-operations.md',
    'docs/learn/use-cases/document-qa-graphrag.md',
    'docs/learn/use-cases/biomedical-ontology.md',
    'docs/learn/use-cases/geospatial-network.md',
    'docs/contributing/style-guide.md',
    'docs/contributing/documentation-map.md',
)
LINK = re.compile(r'\[[^\]]+\]\(([^\s)]+)(?:\s+"[^"]*")?\)')
IMAGE = re.compile(r'<img\s+[^>]*src=["\']([^"\']+)')
FENCE = re.compile(r'^\s*(```|~~~)')


def anchors(path):
    """Collect explicit anchors and GitHub-style heading slugs."""
    contents = path.read_text()
    found = set(re.findall(r'<a\s+(?:id|name)=["\']([^"\']+)', contents))
    counts = Counter()
    in_fence = False
    for line in contents.splitlines():
        if FENCE.match(line):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        match = re.match(r'^#{1,6}\s+(.+?)\s*#*\s*$', line)
        if not match:
            continue
        heading = re.sub(r'<[^>]*>', '', match.group(1))
        heading = re.sub(r'\[([^]]+)\]\([^)]+\)', r'\1', heading).lower()
        slug = re.sub(r'[^\w\- ]', '', heading).replace(' ', '-')
        occurrence = counts[slug]
        counts[slug] += 1
        found.add(f'{slug}-{occurrence}' if occurrence else slug)
    return found


def check():
    errors = []
    anchor_cache = {}
    for name in PAGES:
        source = ROOT / name
        in_fence = False
        for number, line in enumerate(source.read_text().splitlines(), 1):
            if FENCE.match(line):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            targets = [m.group(1) for m in LINK.finditer(line)]
            targets.extend(m.group(1) for m in IMAGE.finditer(line))
            for target in targets:
                url = urlsplit(target)
                if url.scheme or url.netloc:
                    continue
                path = (source.parent / unquote(url.path)).resolve() if url.path else source
                if path.is_dir():
                    path /= 'README.md'
                if not path.exists():
                    errors.append(f'{name}:{number}: missing {target}')
                    continue
                if url.fragment and path.suffix.lower() == '.md':
                    if path not in anchor_cache:
                        anchor_cache[path] = anchors(path)
                    if unquote(url.fragment) not in anchor_cache[path]:
                        errors.append(f'{name}:{number}: missing anchor {target}')
    return errors


if __name__ == '__main__':
    errors = check()
    if errors:
        raise SystemExit('\n'.join(errors))
    print('Checked local links and anchors on public documentation entry pages.')
