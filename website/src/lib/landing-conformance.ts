/**
 * Landing-page standards conformance rows. Each row restates an entry in
 * docs/CAPABILITIES.md#standards-conformance, including its Complete or Partial
 * status. Change that table first.
 */
export interface ConformanceMetric {
  /** Label naming what the value counts, used in drift test failures. */
  readonly label: string;
  /** Exact count or percentage rendered in `result` and expected in CAPABILITIES.md. */
  readonly value: string;
  /** Pattern extracting the value from the row's Scope and evidence cell in CAPABILITIES.md. */
  readonly pattern: RegExp;
  /** Optional pattern extracting the value from `result` when its wording differs from CAPABILITIES.md. */
  readonly resultPattern?: RegExp;
}

export interface ConformanceRow {
  readonly standard: string;
  /** Exact first-column name in docs/CAPABILITIES.md#standards-conformance. */
  readonly publishedStandard: string;
  readonly role: string;
  readonly result: string;
  readonly status: "Complete" | "Partial";
  /** Named quantitative claims carried in `result` and checked against docs/CAPABILITIES.md. */
  readonly metrics: readonly ConformanceMetric[];
}

export const LANDING_CONFORMANCE: readonly ConformanceRow[] = [
  {
    standard: "RDF 1.1 and 1.2",
    publishedStandard: "RDF 1.1 and RDF 1.2",
    role: "Data model",
    result: "Turtle, TriG, N-Triples, and N-Quads syntax tests and RDF 1.2 tests pass",
    status: "Complete",
    metrics: [],
  },
  {
    standard: "SPARQL 1.0, 1.1, and 1.2",
    publishedStandard: "SPARQL 1.0, 1.1, and 1.2",
    role: "Query and update",
    result: "482 SPARQL 1.0, 328 Query, 157 Update, and 269 SPARQL 1.2 tests pass",
    status: "Complete",
    metrics: [
      { label: "SPARQL 1.0", value: "482", pattern: /(?<![\d,.])(\d[\d,]*)\s+SPARQL 1\.0\b/ },
      { label: "Query", value: "328", pattern: /(?<![\d,.])(\d[\d,]*)\s+Query\b/ },
      { label: "Update", value: "157", pattern: /(?<![\d,.])(\d[\d,]*)\s+Update\b/ },
      { label: "SPARQL 1.2", value: "269", pattern: /(?<![\d,.])(\d[\d,]*)\s+SPARQL 1\.2\b/ },
    ],
  },
  {
    standard: "SHACL",
    publishedStandard: "SHACL and SHACLC",
    role: "Validation",
    result: "98 Core and 20 SHACL-SPARQL tests pass",
    status: "Complete",
    metrics: [
      { label: "Core", value: "98", pattern: /(?<![\d,.])(\d[\d,]*)\s+Core\b/ },
      {
        label: "SPARQL",
        value: "20",
        pattern: /(?<![\d,.])(\d[\d,]*)\s+SPARQL\b/,
        resultPattern: /(?<![\d,.])(\d[\d,]*)\s+SHACL-SPARQL\b/,
      },
    ],
  },
  {
    standard: "ShEx 2.2",
    publishedStandard: "ShEx 2.2",
    role: "Validation",
    result: "Syntax suite and 99.9% of validation tests pass",
    status: "Partial",
    metrics: [
      {
        label: "validation pass rate",
        value: "99.9%",
        pattern: /(?<![\d,.])(\d[\d,]*(?:\.\d+)?%)\s+of validation tests\b/,
      },
    ],
  },
  {
    standard: "OWL 2 RL, QL, EL, and DL",
    publishedStandard: "OWL 2 RL, QL, EL, and DL",
    role: "Reasoning",
    result: "97 of 102 RL verdicts match, with native EL and bounded DL",
    status: "Partial",
    metrics: [
      {
        label: "RL verdicts",
        value: "97 of 102",
        pattern: /(?<![\d,.])(\d[\d,]*\s+of\s+\d[\d,]*)\s+RL verdicts\b/,
      },
    ],
  },
  {
    standard: "GeoSPARQL 1.1",
    publishedStandard: "GeoSPARQL 1.1",
    role: "Spatial",
    result: "37 of 44 tests from the Oxigraph suite pass",
    status: "Partial",
    metrics: [
      {
        label: "Oxigraph tests",
        value: "37 of 44",
        pattern: /(?<![\d,.])(\d[\d,]*\s+of\s+\d[\d,]*)\s+Oxigraph tests\b/,
        resultPattern: /(?<![\d,.])(\d[\d,]*\s+of\s+\d[\d,]*)\s+tests from the Oxigraph suite\b/,
      },
    ],
  },
];
