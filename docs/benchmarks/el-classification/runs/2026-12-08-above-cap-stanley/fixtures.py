"""Write the two 370-value ontologies to the directory named on the command line."""

import sys
from pathlib import Path

out = Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)
constraints = {
    "general": ["FunctionalDataProperty(:super)", "SubDataPropertyOf(:d :super)"],
    "scalar": ["SubClassOf(:Both DataMaxCardinality(1 :d))"],
}
for name, constraint in constraints.items():
    lines = [
        "Prefix(:=<urn:dt:>)",
        "Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)",
        "Ontology(",
        *constraint,
        "FunctionalObjectProperty(:s)",
        "SubClassOf(:Count ObjectMinCardinality(2 :r))",
        "SubClassOf(:Both :P0) SubClassOf(:Both :P369)",
        "SubClassOf(:Case ObjectUnionOf(:P0 :P369))",
    ]
    lines.extend(
        f'SubClassOf(:P{i} DataHasValue(:d "{i}"^^xsd:integer))' for i in range(370)
    )
    (out / f"{name}.ofn").write_text("\n".join(lines) + "\n)\n", encoding="utf-8")
