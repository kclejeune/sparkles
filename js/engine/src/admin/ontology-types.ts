import type { OperationOptions, UpdateOptions, CommitReceipt } from '@sparkles-rdf/common';
import type { Configuration } from './types.js';

/** A graph an ontology reads: `"default"` or an IRI. */
export type OntologyGraph = string;
/** What ontology to read (see "Ontology" in API.md). */
export interface OntologySelection {
  /** the graphs read, the default graph when absent; the first takes edits */
  graph?: OntologyGraph | OntologyGraph[];
  /** follow `owl:imports` to graphs of the dataset (true by default) */
  imports?: boolean | 'fetch';
  mode?: 'lenient' | 'strict';
}
/** A read of an ontology at a state, with or without its materialized inferences. */
export interface OntologyRead extends OntologySelection {
  /** the state read, as queries take it: `commit:N`, a snapshot or a time */
  at?: string | number | bigint;
  /** also read the materialized inferences, when the dataset has them */
  inferences?: boolean;
}
/** An OWL 2 axiom in its JSON form: `type` is its functional-style name. */
export interface OwlAxiom {
  type: string;
  annotations?: Configuration[];
  [member: string]: unknown;
}
/** An axiom given to an edit: its JSON form, or a string in functional-style syntax. */
export type AxiomInput = OwlAxiom | string;
/** One axiom of a listing or a diff. */
export interface OntologyAxiom {
  type: string;
  /** the axiom in functional-style syntax with the dataset's prefixes */
  ofn: string;
  axiom: OwlAxiom;
  /** the graph the axiom was read from */
  graph?: string;
}
/** Strict materialized browse reads require an exact commit and reuse sourceId on continuation. */
export interface OntologyMaterializedRead extends OntologyRead {
  sourceId?: string;
}
export interface OntologyMaterializationSource {
  kind: 'materialization';
  sourceId: string;
  profile: 'rdfs' | 'owl-rl';
  producerCommit: bigint;
  commit: bigint;
  boundStoreId: string;
  familyId: string;
  inputGraphs: string[];
  inputGraphCount: number;
  inputGraphsTruncated: boolean;
  warnings: string[];
  warningCount: number;
  warningsTruncated: boolean;
  complete: null;
  consistency: 'unknown';
  justifications: 'unavailable';
}

/** The inferences an inferred read included, and their freshness. */
export interface OntologyInferences {
  included: boolean;
  graph?: string;
  profile?: string;
  stale?: boolean | null;
  commitsSince?: bigint | null;
  reason?: string | null;
}
/** What every ontology answer says about the read. */
export interface OntologyFetchReport {
  fetchedImports?: string[];
  fetchWarnings?: string[];
}
export interface OntologyState extends OntologyFetchReport {
  dataset: string;
  commit: bigint;
  mode: string;
  graphs: string[];
  imports: { iri: string; graph: string | null }[];
  warnings: string[];
  inferences?: OntologyInferences;
}
export interface OntologySummary extends OntologyState {
  header: {
    iri: string | null;
    versionIri: string | null;
    imports: string[];
    annotations: string[];
  };
  axioms: Record<string, number>;
  axiomCount: number;
  entities: Record<string, number>;
  triples: number;
  unmapped: number;
  diagnostics: Configuration;
  cached: boolean;
}
export interface KeptSelector {
  classification?: 'kept';
  elOnly?: boolean;
  resultId?: string;
}
export interface OntologyAxiomQuery extends OntologyRead, KeptSelector {
  /** axiom types such as `SubClassOf`, or a list such as `SubClassOf,ClassAssertion` */
  type?: string | string[];
  /** keep the axioms that mention this IRI */
  about?: string;
  /** also list the assertions the store holds */
  assertions?: boolean;
}
export interface OntologyAxiomPage extends OntologyState {
  axioms: OntologyAxiom[];
  total: number;
  offset: number;
  next: bigint | null;
}
/** A miss reports its classification status and has no inferred page. */
export interface KeptAxiomPage extends Omit<KeptClassification, 'page'>, OntologyFetchReport {
  source: 'keptClassification';
  axioms: OntologyAxiom[] | null;
  total: number | null;
  limit: number;
  offset: number;
  next: bigint | null;
}
/** One entity of a listing: its kind and IRI. */
export interface OntologyEntityRef {
  kind: string;
  iri: string;
}
export interface OntologyEntityPage extends OntologyState {
  entities: OntologyEntityRef[];
  total: number;
  offset: number;
  next: bigint | null;
}
/** One entity an ontology search found, as `GET /api/v1/datasets/{ds}/ontology/search` lists it. */
export interface OntologySearchHit {
  type: 'entity';
  iri: string;
  /** `class`, `objectProperty`, `concept` and the other kinds the search filters by */
  kinds: string[];
  label: string | null;
  labelLang: string | null;
  shortForm: string | null;
  deprecated: boolean;
  match: {
    /** `label`, `synonym`, `shortForm` or `definition` */
    field: string;
    property: string | null;
    text: string;
    lang: string | null;
    /** `exact`, `prefix`, `words` or `fuzzy` */
    kind: string;
    distance: number;
    tier: number;
    /** `[start, end)` ranges of `text` in UTF-16 code units */
    highlight: [number, number][];
  };
}
/** One page of an ontology search. */
export interface OntologySearchPage extends OntologyFetchReport {
  inferences?: OntologyInferences;
  dataset: string;
  commit: bigint;
  graphs: string[];
  imports: { iri: string; graph: string | null }[];
  warnings: string[];
  query: string;
  results: OntologySearchHit[];
  offset: number;
  limit: number;
  more: boolean;
  next: bigint | null;
  /** `current`, `updated` or `built` */
  index: string;
}
/** An entity as the browser's answers name it: its label, short form and kinds. */
export interface OntologyName {
  iri: string;
  label: string | null;
  labelLang: string | null;
  /** its `oboInOwl:id`, `skos:notation`, prefixed name or local name */
  shortForm: string | null;
  kinds: string[];
  deprecated: boolean;
}
/** A node of a hierarchy, with the numbers of its direct children and parents. */
export interface OntologyHierarchyNode extends OntologyName {
  equivalenceCount?: number;
  children: number;
  parents: number;
}
/** One level of a hierarchy, as `GET /api/v1/datasets/{ds}/ontology/hierarchy` answers it. */
export interface OntologyHierarchy extends OntologyFetchReport {
  inferenceSource?: OntologyMaterializationSource;
  nextAfter?: string | null;
  hierarchyBasis?: 'directEquivalenceGroups';
  dataset: string;
  commit: bigint;
  graphs: string[];
  imports: { iri: string; graph: string | null }[];
  warnings: string[];
  kind: string;
  node: OntologyHierarchyNode | null;
  children: OntologyHierarchyNode[];
  total: number;
  offset: number;
  limit: number;
  next: bigint | null;
  /** `label`, or `iri` for a node with more than 20,000 children */
  order: string;
  /** where the roots came from: `ontology`, `scheme` or `computed` */
  roots?: string;
  deprecatedRoots?: number;
  ancestors?: {
    nodes: OntologyHierarchyNode[];
    /** `[child, parent]` IRI pairs */
    edges: [string, string][];
    truncated: boolean;
  };
}
/** A lexical page of asserted named individuals or their type buckets. */
export interface OntologyIndividuals extends OntologyFetchReport {
  inferenceSource?: OntologyMaterializationSource;
  typeBasis?: 'materializedNamedTypes';
  dataset: string;
  commit: bigint;
  order: 'iri';
  groups: { type: OntologyName | null; total: number | null }[];
  individuals: (OntologyName & { types: OntologyName[] })[];
  total: number;
  /** A lexical cursor; the empty string continues after the Untyped bucket. */
  next: string | null;
  warnings: string[];
}
/** The statements of one predicate that point at an entity. */
export interface OntologyIncoming {
  property: string;
  count: number;
  more: boolean;
  subjects: string[];
}
/** What the graphs say about one entity, as `GET /api/v1/datasets/{ds}/ontology/term` answers it. */
export interface OntologyTerm extends OntologyName, OntologyFetchReport {
  inferenceSource?: OntologyMaterializationSource;
  dataset: string;
  commit: bigint;
  graphs: string[];
  imports: { iri: string; graph: string | null }[];
  warnings: string[];
  types: string[];
  ontologies: { graph: string; ontology: string | null }[];
  statements: {
    property: string;
    /** an IRI, or a literal in its JSON form */
    value: string | Configuration;
    graph: string;
    annotations: { property: string; value: string | Configuration }[];
  }[];
  statementsTruncated: boolean;
  /** the literal forms of the entity's SKOS-XL labels */
  xlLabels: { property: string; value: Configuration; graph: string }[];
  axioms: OntologyAxiom[];
  mentions: { axioms: OntologyAxiom[]; total: number; truncated: boolean };
  incoming: OntologyIncoming[];
  usage: OntologyIncoming | null;
  names: Record<string, Omit<OntologyName, 'iri'>>;
}
/** An expression of an entity answer: its functional-style form and its JSON form. */
export interface OntologyExpression {
  ofn: string;
  expression: unknown;
}
/** What the ontology says about one entity, by kind (see "Ontology" in API.md). */
export interface OntologyEntity extends OntologyState {
  classification?: Omit<KeptClassification, 'page'>;
  iri: string;
  kinds: string[];
  labels: Configuration[];
  annotations: { ofn: string; annotation: Configuration }[];
  class?: {
    superClasses: OntologyExpression[];
    subClasses: OntologyExpression[];
    equivalentClasses: OntologyExpression[];
    disjointClasses: OntologyExpression[];
    disjointUnions: OntologyExpression[][];
    keys: { objectProperties: OntologyExpression[]; dataProperties: string[] }[];
    instances: OntologyExpression[];
  };
  objectProperty?: {
    domains: OntologyExpression[];
    ranges: OntologyExpression[];
    superProperties: OntologyExpression[];
    subProperties: OntologyExpression[];
    equivalentProperties: OntologyExpression[];
    disjointProperties: OntologyExpression[];
    inverseProperties: OntologyExpression[];
    characteristics: string[];
  };
  dataProperty?: {
    domains: OntologyExpression[];
    ranges: OntologyExpression[];
    superProperties: string[];
    subProperties: string[];
    equivalentProperties: string[];
    disjointProperties: string[];
    functional: boolean;
  };
  annotationProperty?: {
    superProperties: string[];
    subProperties: string[];
    domains: string[];
    ranges: string[];
  };
  datatype?: { definitions: OntologyExpression[] };
  namedIndividual?: {
    types: OntologyExpression[];
    sameIndividuals: OntologyExpression[];
    differentIndividuals: OntologyExpression[];
    assertions: OntologyAxiom[];
  };
  assertions: boolean;
  truncated: boolean;
}
export interface OntologyCheck extends OntologyState {
  conforms: boolean;
  assertions: boolean;
  reports: Configuration[];
}
export interface OntologyEdit {
  added: bigint;
  present: number;
  removed: bigint;
  absent: string[];
  declared: string[];
  inserted: bigint;
  deleted: bigint;
  kept: number;
  committed: boolean;
}
export interface OntologyDiff {
  dataset: string;
  from: number;
  to: number;
  graphs: string[];
  mode: string;
  assertions: boolean;
  added: OntologyAxiom[];
  removed: OntologyAxiom[];
  addedCount: number;
  removedCount: number;
  truncated: boolean;
  changedQuads: number;
  method: string;
}
/** One node of a taxonomy: equivalent classes and the nodes of the direct superclasses. */
export interface OntologyTaxonomyNode {
  node: number;
  classes: string[];
  parents: number[];
  parentClasses: string[];
  children: number;
}
/** An axiom a classification leaves out (`rule`, `message`) or uses in part (`partial`). */
export interface OntologyExcluded extends OntologyAxiom {
  rule?: string;
  message?: string;
  partial?: string;
}

/** Typed diagnostics on the new bounded kept-result surfaces. Legacy lists keep OntologyExcluded. */
export interface ClassificationExcluded extends OntologyAxiom {
  gap:
    | { kind: 'omitted'; rule: string; message: string }
    | { kind: 'partiallyUsed'; reason: string };
}
export interface ClassificationSource {
  boundStoreId: string;
  familyId: string;
  commit: bigint;
  inputFingerprint: string;
  contentFingerprint: string;
  producer: {
    assertions: boolean;
    elOnly: boolean;
    partialRequested: boolean;
    expansion: string;
  };
}

/** Immutable producer identity of a kept or explicitly projected classification. */
export interface ClassificationResult {
  resultId: string;
  classifiedCommit: bigint;
  boundStoreId: string;
  familyId: string;
  inputFingerprint: string;
  sourceFingerprint: string;
  contentFingerprint: string;
  imports: 'dataset' | 'none';
  mode: 'lenient' | 'strict';
  assertions: boolean;
  elOnly: boolean;
  partialRequested: boolean;
  expansion: 'cautious' | 'eager';
  sourceCounts: {
    requestedGraphs: number;
    resolvedGraphs: number;
    imports: number;
    warnings: number;
  };
  capabilities: string[];
  justifications: 'unavailable' | 'partial';
}
export interface ClassificationOutcome {
  tier: string;
  partial: boolean;
  complete: boolean;
  consistency: 'consistent' | 'inconsistent' | 'unknown';
  excludedCount: number;
  incompleteCount: number;
  unmappedCount: number;
}
export type ClassificationSourceRow =
  | { kind: 'requestedGraph'; ordinal: number; graph: string }
  | { kind: 'resolvedGraph'; ordinal: number; graph: string; requested: boolean }
  | { kind: 'import'; ordinal: number; iri: string; location: string | null; graph: string | null }
  | { kind: 'warning'; ordinal: number; message: string };
export type ClassificationPart =
  | 'status'
  | 'roots'
  | 'parents'
  | 'children'
  | 'equivalents'
  | 'sources'
  | 'excluded'
  | `${'object' | 'data'}${'Roots' | 'Parents' | 'Children' | 'Equivalents'}`
  | 'typeRoots'
  | 'types'
  | 'members';
export type ClassificationName = Pick<OntologyName, 'iri' | 'label' | 'labelLang'>;
export interface KeptClassification extends OntologyFetchReport {
  dataset: string;
  commit: bigint;
  status: 'available' | 'running' | 'mismatch' | 'unavailable';
  reason: string | null;
  result: ClassificationResult | null;
  outcome: ClassificationOutcome | null;
  entity: {
    iri: string;
    present: boolean;
    unsatisfiable: boolean | null;
    representative?: string | null;
    equivalenceCount?: number | null;
    children?: number | null;
    parents?: number | null;
  } | null;
  activity: { kind: string; commit: bigint } | null;
  staleCommit: bigint | null;
  page: {
    part: ClassificationPart;
    about: string | null;
    offset: number;
    limit: number;
    total: number;
    items: (
      | ClassificationName
      | (ClassificationName & { equivalenceCount: number })
      | ClassificationSourceRow
      | ClassificationExcluded
    )[];
    nextOffset: number | null;
  } | null;
}
export interface OntologyFrameClassification {
  dataset: string;
  commit: bigint;
  classificationSource: ClassificationSource;
  frame: {
    iri: string;
    result: ClassificationResult;
    outcome: ClassificationOutcome;
    unsatisfiable: boolean;
    incomplete: boolean;
    parents: {
      total: number;
      limit: number;
      truncated: boolean;
      items: (ClassificationName & { equivalenceCount: number })[];
    };
    equivalents: { total: number; limit: number; truncated: boolean; items: ClassificationName[] };
    excluded: { total: number; limit: number; truncated: boolean; items: ClassificationExcluded[] };
    sources: { total: number; truncated: boolean; items: ClassificationSourceRow[] };
    retention: { kept: boolean; resultId: string | null };
  };
}
/** The OWL 2 EL classification of an ontology (spec F24). */
export interface OntologyClassification extends OntologyState {
  classificationSource: ClassificationSource;
  resultId: string;
  /** false only when the ontology is proved inconsistent; see `consistency` */
  consistent: boolean;
  /**
   * whether the ontology has a model as far as the run knows: `unknown` for a partial
   * answer that did not decide it, or when a left-out axiom could make it inconsistent
   */
  consistency: 'consistent' | 'inconsistent' | 'unknown';
  /**
   * whether the answer is complete for the whole ontology: false when an axiom is left
   * out or used in part, or the answer is partial, so that entailments may be missing
   */
  complete: boolean;
  /**
   * whether the answer is complete for the axioms the run took, as a profile reasoner
   * such as ELK reports it: false only for a partial answer
   */
  completeForTaken: boolean;
  /** true for the partial answer of a run that its deadline, cancellation or memory budget stopped */
  partial: boolean;
  /** the rules the ontology's axioms need */
  tier: 'el' | 'horn' | 'disjunctive';
  /**
   * the classes whose superclasses, equivalent classes or satisfiability the answer may
   * miss: those a partial answer left open and those whose bottom-locality module holds
   * a left-out axiom
   */
  incompleteCount: number;
  /** those classes, the first `limit`, in IRI order */
  incomplete: string[];
  /** whether the dataset's kept classification of the same state answered */
  reused: boolean;
  classes: number;
  nodeCount: number;
  unsatisfiableCount: number;
  unsatisfiable: string[];
  excludedCount: number;
  excluded: OntologyExcluded[];
  /**
   * the first 100 triples of the input that map to no axiom, as N-Triples terms, which
   * leave the answer incomplete; `stats.unmapped` counts them all (the OWL API calls
   * such triples unparsed)
   */
  unmappedTriples: { subject: string; predicate: string; object: string }[];
  /** whether `stats.unmapped` counts more triples than `unmappedTriples` lists */
  unmappedTruncated: boolean;
  stats: Configuration;
  nodes?: OntologyTaxonomyNode[];
  next?: number;
  class?: OntologyTaxonomyNode & {
    iri: string;
    unsatisfiable: boolean;
    incomplete: boolean;
    childClasses: string[];
    superClasses: string[];
  };
  written?: OntologyEdit;
}
/** What `ontology.parse` reads Manchester text as. */
export type ManchesterAs = 'classExpression' | 'dataRange' | 'individual' | 'literal' | 'axiom';
/** Manchester text read against the ontology (spec F21, item 608). */
export interface ManchesterParsed extends OntologyState {
  as: ManchesterAs;
  /** the value in its JSON form */
  value: unknown;
  ofn: string;
  manchester: string | null;
}
/** The answers a DL query can ask for. */
export type DlAnswer =
  | 'equivalents'
  | 'superclasses'
  | 'directSuperclasses'
  | 'subclasses'
  | 'directSubclasses'
  | 'instances';
/** An axiom outside the profile of the engine that answered a DL query. */
export interface DlGap extends Partial<OntologyAxiom> {
  message: string;
  rule: string | null;
  partial: boolean;
  manchester?: string | null;
}
/** A DL query's answers and the reasoning that found them (spec U12). */
export interface DlQueryAnswer extends OntologyState {
  expression: { manchester: string; ofn: string; json: unknown };
  reasoning: {
    engine: 'el' | 'rl';
    title: string;
    why: string;
    /** whether the classifier ran in EL-only (ELK) mode; always populated by the current engine */
    elOnly?: boolean;
    complete: boolean;
    instancesComplete: boolean | null;
    gapCount: number;
    gaps: DlGap[];
    notes: string[];
  };
  satisfiable: boolean | null;
  consistent: boolean | null;
  incremental: boolean;
  elapsedMs: number;
  counts: Partial<Record<DlAnswer, number>>;
  equivalents?: string[];
  superclasses?: string[];
  directSuperclasses?: string[];
  subclasses?: string[];
  directSubclasses?: string[];
  instances?: string[];
}
