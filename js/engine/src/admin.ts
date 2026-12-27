import type { Dataset } from './index.js';
import type {
  RDF,
  OperationOptions,
  QuerySetting,
  DescribeOptions,
  QueryOptions,
  UpdateOptions,
  CommitReceipt,
} from '@sparkles-rdf/common';
import {
  InvalidInputError,
  QueryTimeoutError,
  decodeTerm,
  unsigned,
  supportedOptions,
  aggregateSetting,
  describeOptions,
} from '@sparkles-rdf/common';
export type Configuration = Record<string, unknown>;
/** What a clone made with `jobs: true` took of its source's job records. */
export interface ClonedJobs {
  /** The runs copied, ended ones included. */
  runs: number;
  /** The copied runs that had not ended, which wait paused in the clone. */
  paused: number;
  /** The outbox deliveries copied. */
  deliveries: number;
  /** The recurring jobs copied, all paused. */
  schedules: number;
  /** The runs of maintained analyses, which are not copied. */
  skipped: number;
}
/** A claimed job run and its lease. The bearer token is returned only here. */
export interface JobLease {
  run: string;
  attempt: string;
  number: number;
  generation: number;
  version: bigint;
  token: string;
  leaseExpiresMs: number;
  definition: string;
  kind: string;
  kindVersion: number;
  payload: unknown;
  checkpoint?: string;
  inputs: { branchId: string; seq: bigint }[];
  graphs: string[];
}
/** The result of a `quads` run. */
export interface JobPublication {
  /** A UUID that the worker keeps across retries of this publication. */
  operation: string;
  /** N-Quads lines, one quad each, in the definition's graphs. */
  insert?: string[];
  delete?: string[];
  checkpoint?: string;
  message?: string;
  deliveries?: {
    destination: string;
    eventType: string;
    schemaVersion: number;
    payload: unknown;
    stream?: string;
  }[];
  expectedVersion?: number | bigint;
}
/** The receipt of a publication. */
export interface JobPublished {
  run: string;
  publication: string;
  commit: bigint;
  committed: boolean;
  version: bigint;
  inserted: bigint;
  deleted: bigint;
  replayed: boolean;
}
export interface JobFailure {
  /** A diagnostic that the worker has redacted. */
  reason: string;
  /** Whether another attempt may succeed. */
  transient?: boolean;
  retryAfterMs?: number;
  expectedVersion?: number | bigint;
}
export type InferenceProfile = 'auto' | 'rdfs' | 'rdfs-simple' | 'owl-rl' | 'owl-ql' | 'rules';
/** The dataset's query-time reasoning setting in its HTTP JSON form. */
export interface InferencePolicy {
  default?: 'false' | 'materialized' | 'demand' | 'auto';
  profile?: InferenceProfile;
  requestedProfile?: InferenceProfile;
  rules?: string;
  inputs?: Configuration;
  budget?: { maxDerived?: number; maxMillis?: number; maxUnion?: number };
  stale?: 'derive' | 'allow';
  queryReasoningFormat?: number;
}
export interface CommitInfo {
  seq: bigint;
  parent?: bigint | null;
  kind: string;
  quads: bigint;
  inserted: bigint;
  deleted: bigint;
  timestamp: string;
  message?: string;
}
export interface DatasetInfo {
  id: string;
  branch: string;
  quads: bigint;
  head: CommitInfo;
}
export interface SnapshotInfo {
  name: string;
  seq: bigint;
  commit: CommitInfo | null;
  createdMs: number;
  note: string | null;
  expiresMs: number | null;
  reconstructable: boolean;
  warm: boolean;
}
export interface BranchInfo {
  name: string;
  id: string;
  protected: boolean;
  note?: string;
  head: CommitInfo;
  upstream?: string;
}
/** What relinking a branch to main's index did. */
export interface RelinkResult {
  generation: string;
  quads: bigint;
  baseCommit: bigint;
  caughtUpCommits: bigint;
  abandoned?: string;
  mode: string;
  lockMs: number;
  buildMs: number;
  totalMs: number;
  [key: string]: unknown;
}
export interface MergeResult {
  merged: boolean;
  upToDate?: boolean;
  report?: Configuration;
  conflicts?: Configuration;
}
export interface GuardOutcome {
  installed: boolean;
  removed?: boolean;
  validation?: Configuration;
}
export interface ValidationReport {
  conforms: boolean;
  results: Configuration[];
  turtle?: string;
  warnings?: string[];
}
export interface Change {
  op: 'add' | 'remove';
  quad: RDF.Quad;
}
export interface CommitChanges {
  commit: CommitInfo;
  added: bigint;
  removed: bigint;
  complete: boolean;
  changes: Change[];
}
export interface ChangePage {
  after: bigint;
  next: bigint;
  head: CommitInfo;
  commits: CommitChanges[];
}
export interface HistoryStatus {
  head: bigint;
  reconstructable: [bigint, bigint][];
  bytes: bigint;
  firstCommit: bigint;
  snapshots: number;
  generations: Configuration[];
  [key: string]: unknown;
}
export type AdminCall = <T>(
  op: string,
  args?: Configuration,
  options?: UpdateOptions,
  lock?: boolean,
) => Promise<T>;
export interface Setting<T = Configuration> {
  get(options?: OperationOptions): Promise<T>;
  set(value: T, options?: UpdateOptions): Promise<unknown>;
  reset(options?: UpdateOptions): Promise<unknown>;
}
function querySetting<T>(
  call: AdminCall,
  name: string,
  validate: (value: T) => T,
): QuerySetting<T> {
  return {
    get: (o) => call(`settings.${name}.get`, {}, o, false),
    set: async (value, o) =>
      call(`settings.${name}.set`, validate(value) as Configuration, o, true),
    reset: (o) => call(`settings.${name}.reset`, {}, o, true),
  };
}
const at = (v: string | number | bigint = 'head') =>
  typeof v === 'string' ? v : 'commit:' + unsigned(v);
const setting = <T>(call: AdminCall, name: string): Setting<T> => ({
  get: (o) => call(`settings.${name}.get`, {}, o, false),
  set: (value, o) => call(`settings.${name}.set`, value as Configuration, o, true),
  reset: (o) => call(`settings.${name}.reset`, {}, o, true),
});
/** What a graph overview request groups and how (see "Graph overview" in API.md). */
export interface GroupsRequest {
  /**
   * A class IRI, or a group id from an earlier answer. It is left out only with
   * `by: { reports }`, which groups the whole dataset.
   */
  within?: { class: string } | { group: string };
  by?:
    | 'auto'
    | 'members'
    | { community: string }
    | { property: string; buckets?: number }
    /**
     * The GraphRAG community hierarchy (C22), starting at `level`, which is 0 by default.
     * `graph` is the reports graph and defaults to `urn:x-sparkles:graphrag:reports`.
     */
    | { reports: { level?: number; graph?: string } };
  /** Groups or members, 1 to 5,000 (the default). */
  limit?: number;
  /** A commit, a time or a named snapshot (`snapshot:<name>`). */
  at?: number | bigint | Date | string;
}
/** The options of `graph.groups`: those of a query that bear on the view and the budgets. */
export type GroupsOptions = Omit<
  QueryOptions,
  'at' | 'execution' | 'allowMaterialization' | 'bindings' | 'factory' | 'batchSize' | 'batchBytes'
>;
/** A GraphRAG report's review status (C22). */
export type GroupReportStatus = 'unreviewed' | 'reviewed' | 'rejected' | 'stale' | 'failed';
/** The answer of `graph.groups`. `commit` is the commit the answer was computed at. */
export interface GroupsAnswer {
  commit: bigint;
  within: {
    class?: string;
    group?: string;
    size: number;
    /**
     * The reports graph of a GraphRAG grouping, absent when the caller may not read it, and
     * the level it started at.
     */
    reports?: { graph?: string; level: number };
    community?: string;
    level?: number;
    title?: string;
    folded?: boolean;
  };
  grouping: {
    kind: 'members' | 'values' | 'ranges' | 'communities' | 'reports';
    predicate: string | null;
    level?: number;
  };
  communities: boolean;
  groups: {
    id: string;
    label: string;
    size: number;
    top: { iri: string; label?: string }[];
    /** The community of a GraphRAG group, null for the members that no child holds. */
    community?: string | null;
    level?: number;
    /** The number of communities one level below. */
    children?: number;
    /** The community's report, null when it has none. */
    report?: { iri: string; title: string | null; status: GroupReportStatus | null } | null;
    /** True for the members that no community below holds. */
    folded?: boolean;
  }[];
  members?: { iri: string; label?: string; class?: string }[];
  edges: { source: string; target: string; predicate: string | null; count: number }[];
  truncated: boolean;
  note?: string;
  /** False for a GraphRAG grouping that the caller may not read or that has no reports. */
  available?: boolean;
  unavailable?: 'access' | 'none';
  reason?: string;
  levels?: { level: number; communities: number }[];
}
export interface MappingInputs {
  sources?: Record<string, string>;
  connections?: Record<string, string>;
  directory?: string;
  base?: string;
}
export type MappingRunOptions = MappingInputs &
  UpdateOptions & {
    version?: number | bigint;
    replace?: boolean;
    author?: string;
    message?: string;
  };
export interface MappingRun {
  receipt: CommitReceipt;
  stats: { rows: bigint; quads: bigint; warnings: string[]; joins: string[] };
}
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
/** One entity an ontology search found, as `GET /$/ontology/{ds}/search` lists it. */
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
/** One level of a hierarchy, as `GET /$/ontology/{ds}/hierarchy` answers it. */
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
/** What the graphs say about one entity, as `GET /$/ontology/{ds}/term` answers it. */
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
/** Evidence settings status and currently protected or detached role graphs (spec C25). */
export interface EvidenceSettingsStatus {
  settings: Configuration;
  digest: string | null;
  revision: bigint;
  managed: string[];
  detached: string[];
}
/** One commit named by a durable evidence source hold. */
export interface EvidenceHoldCommit {
  branch: string | null;
  branchId: string;
  commit: bigint;
}
/** A durable evidence source hold. */
export interface EvidenceHold {
  id: string;
  owner: string;
  created: string;
  commits: EvidenceHoldCommit[];
}
/** A page of evidence source holds. */
export interface EvidenceHoldsPage {
  holds: EvidenceHold[];
  next: string | null;
  heldCommits: number;
  maxCommits: number;
}
/** The result of acquiring a durable evidence source hold. */
export interface EvidenceHoldAcquired {
  created: boolean;
  hold: EvidenceHold;
}
/** Common options for evidence operations targeting a branch and principal. */
export type EvidenceWriteOptions = OperationOptions & {
  branch?: string;
  principal?: string;
  author?: string;
};
/** Options for read-only evidence operations targeting an optional branch. */
export type EvidenceReadOptions = OperationOptions & {
  branch?: string;
};
/** Dry-run preview summary of an evidence write operation. */
export interface EvidenceDryRun {
  wouldCommit: boolean;
  inserted: bigint;
  deleted: bigint;
  error: string | null;
}
/** One record created or matched by an evidence proposal. */
export interface EvidenceProposedRecord {
  key: string;
  kind: string;
  iri: string;
  graph: string;
  recordDigest: string;
  existing: boolean;
}
/** Outcome of proposing claims and evidence records. */
export interface EvidenceProposeResult {
  operation: string;
  committed: boolean;
  replayed: boolean;
  commit: bigint;
  branchId: string;
  firstAvailableAt: string | null;
  hold: string | null;
  records: EvidenceProposedRecord[];
  dryRun?: EvidenceDryRun;
}
/** A triple added to or removed from an evidence projection graph. */
export interface EvidenceProjectionChange {
  output: string;
  triple: string;
}
/** A new revision of a matching policy's resolution map. */
export interface EvidenceMapChange {
  policy: string;
  revision: string;
  number: bigint;
  previous: string | null;
  decisionsAdded: string[];
  decisionsEnded: string[];
  entities: string[];
}
/** Supports, projected triples and map revisions changed by a review or withdrawal. */
export interface EvidenceChanged {
  supportsAdded: string[];
  supportsEnded: string[];
  inserted: EvidenceProjectionChange[];
  removed: EvidenceProjectionChange[];
  map?: EvidenceMapChange;
}
/** One recorded review decision. */
export interface EvidenceDecisionResult {
  key: string;
  iri: string;
  target: string;
  disposition: string;
  supersedes: string | null;
  support: string | null;
  notProjected: string | null;
  conflicts: string[];
}
/** Outcome of reviewing claims or identity proposals under a policy. */
export interface EvidenceReviewResult {
  operation: string;
  committed: boolean;
  replayed: boolean;
  commit: bigint;
  branchId: string;
  decisions: EvidenceDecisionResult[];
  changed: EvidenceChanged;
  mapRevision: string | null;
  dryRun?: EvidenceDryRun;
}
/** One recorded claim withdrawal. */
export interface EvidenceWithdrawalResult {
  key: string;
  iri: string | null;
  target: string;
  existing: boolean;
}
/** Outcome of withdrawing claim occurrences. */
export interface EvidenceWithdrawResult {
  operation: string;
  committed: boolean;
  replayed: boolean;
  commit: bigint;
  branchId: string;
  withdrawals: EvidenceWithdrawalResult[];
  changed: EvidenceChanged;
  dryRun?: EvidenceDryRun;
}
/** A verified stored-fact reference. */
export interface EvidenceResolvedStoredFact {
  key: string;
  storedFact: {
    datasetId: string;
    branchId: string;
    commit: bigint;
    servedBy: string;
    graph: string | null;
    reifier: string | null;
  };
}
/** Verified character span of a resolved passage record. */
export interface EvidenceResolvedSpan {
  rendition: string;
  start: bigint;
  end: bigint;
  textDigest: string;
}
/** A verified authenticated evidence record reference. */
export interface EvidenceResolvedRecord {
  key: string;
  record: {
    iri: string;
    kind: string;
    graph: string;
    receipt: {
      iri: string;
      datasetId: string;
      branchId: string;
      commit: bigint;
    };
    contentDigest: string | null;
    recordDigest: string | null;
    span: EvidenceResolvedSpan | null;
  };
}
/** One resolved reference returned by `evidence.resolve`. */
export type EvidenceResolvedReference = EvidenceResolvedStoredFact | EvidenceResolvedRecord;
/** Claim verdicts at one recorded state and valid-time selection. */
export interface EvidenceValidityResult {
  datasetId: string;
  branchId: string;
  commit: bigint;
  profile: number;
  profileDigest: string;
  candidate: { name: string; version: bigint; digest: string };
  candidateDigest: string;
  claimGraphs: string[];
  validTime:
    | { kind: 'at'; instant_ms: number }
    | { kind: 'between'; start_ms: number; end_ms: number };
  verdictPolicy: string | { outsideOnly: { include_unknown: boolean } } | null;
  rows: {
    bindings: Record<string, string | null>;
    temporalVerdict: 'definite' | 'possible' | 'unknown' | 'outside';
    sourceRevision: string | null;
    interval: string | null;
    reason: string | null;
  }[];
}

/** Outcome of resolving stored-fact and record references. */
export interface EvidenceResolveResult {
  resolved: EvidenceResolvedReference[];
}
/** Review state, current decision and origin of one claim occurrence. */
export interface EvidenceClaimOccurrence {
  claim: string;
  graph: string;
  state: 'accepted' | 'rejected' | 'needs-evidence' | 'unreviewed' | 'withdrawn';
  decision: string | null;
  decisionVersion: number | null;
  kind: 'reported' | 'observation' | 'hypothesis' | 'preference';
  polarity: 'positive' | 'negative' | 'uncertain';
  proposition: string;
  revision: string | null;
  source: string | null;
  by: string | null;
  origin: 'instructions' | 'source';
}
/** Outcome of reading claim states under a review policy. */
export interface EvidenceClaimStatesResult {
  policy: string;
  commit: bigint;
  claims: (EvidenceClaimOccurrence | null)[];
}
/** Resolution of one entity through a matching policy's resolution map. */
export interface EvidenceResolvedEntity {
  entity: string;
  representative: string;
  members: string[];
  membersComplete: boolean;
  decisions: string[];
}
/** Outcome of resolving entities under a matching policy. */
export interface EvidenceEntitiesResult {
  policy: string;
  revision: string | null;
  number: bigint;
  commit: bigint;
  entities: EvidenceResolvedEntity[];
}
/** One authenticated assessment depending on a changed record. */
export interface EvidenceDependent {
  assessment: string;
  graph: string;
  on: string;
  dependence: 'target' | 'used';
  depth: number;
}
/** Outcome of finding dependent assessments. */
export interface EvidenceDependentsResult {
  commit: bigint;
  dependents: EvidenceDependent[];
}

export type MemoryRead = Configuration & {
  branch?: string;
  graphs?: string[];
  atCommit?: number | bigint;
  timeoutSeconds?: number;
};
export type MemoryTimeline = MemoryRead & {
  entity: string;
  predicates?: string[];
  validAt?: string;
  validBetween?: [string, string];
  verdicts?: ('definite' | 'possible' | 'unknown' | 'outside')[];
  includeSuperseded?: boolean;
  order?: 'recorded' | 'valid';
  limit?: number;
};
export type MemoryResult = Configuration & { dataset: string; branch?: string; commit: bigint };
export type MemoryAssertion = Configuration & {
  graph?: string;
  branch?: string;
  facts?: (Configuration & { s: string; p: string; o: string })[];
  dryRun?: boolean;
  ifHead?: number | bigint;
  idempotencyKey?: string;
};
export type ShapeTemplateRequest = {
  branch?: string;
  shapesGraph?: string;
  class?: string;
  graph?: string;
  subject?: string;
  values?: Record<string, string[]>;
  timeoutSeconds?: number;
};

export class Administration {
  readonly snapshots;
  readonly history;
  readonly settings;
  readonly prefixes;
  readonly jobs;
  readonly views;
  readonly gate;
  readonly queries;
  readonly mappings;
  readonly ontology;
  readonly algorithms;
  readonly graph;
  readonly branches;
  readonly indexes;
  readonly reasoning;
  readonly validation;
  readonly evidence;
  readonly agentMemory;
  constructor(
    private call: AdminCall,
    getBranch: (name: string) => Promise<Dataset>,
    runQuery: (
      name: string,
      params: Configuration,
      options: any,
    ) => Promise<import('@sparkles-rdf/common').QueryResult>,
  ) {
    this.prefixes = {
      list: (o?: OperationOptions) => call<Record<string, string>>('prefixes.list', {}, o, false),
      set: (prefix: string, iri: string, o?: UpdateOptions) =>
        call<void>('prefixes.set', { prefix, iri }, o, true),
      delete: (prefix: string, o?: UpdateOptions) =>
        call<boolean>('prefixes.delete', { prefix }, o, true),
    };
    this.snapshots = {
      list: (o?: OperationOptions) => call<SnapshotInfo[]>('snapshots.list', {}, o, false),
      get: (name: string, o?: OperationOptions) =>
        call<SnapshotInfo | null>('snapshots.get', { name }, o, false),
      create: (
        name: string,
        options: {
          at?: string | number | bigint;
          note?: string;
          expiresMs?: number;
          warm?: boolean;
        } & UpdateOptions = {},
      ) =>
        call<{ snapshot: SnapshotInfo; created: boolean }>(
          'snapshots.create',
          { ...options, name, at: at(options.at) },
          options,
          true,
        ),
      delete: (name: string, o?: UpdateOptions) =>
        call<boolean>('snapshots.delete', { name }, o, true),
    };
    this.history = {
      tick: (o?: UpdateOptions) => call<Configuration>('history.tick', {}, o, true),
      query: async (
        options: OperationOptions & {
          from?: string | number | bigint;
          to?: string | number | bigint;
          limit?: number;
        } = {},
      ) => {
        const p = await call<any>(
          'history.query',
          {
            ...options,
            from: options.from === undefined ? undefined : at(options.from),
            to: options.to === undefined ? undefined : at(options.to),
          },
          options,
          false,
        );
        for (const change of p.changes) change.quad = decodeTerm(change.quad);
        return p as Configuration;
      },
      status: (o?: OperationOptions) => call<HistoryStatus>('history.status', {}, o, false),
      commit: (reference: string | number | bigint = 'head', o?: OperationOptions) =>
        call<CommitInfo | null>('history.commit', { reference: at(reference) }, o, false),
      commits: (
        options: {
          before?: number | bigint;
          after?: number | bigint;
          limit?: number;
        } & OperationOptions = {},
      ) =>
        call<Configuration>(
          'history.commits',
          {
            ...options,
            before: options.before === undefined ? undefined : unsigned(options.before),
            after: options.after === undefined ? undefined : unsigned(options.after),
          },
          options,
          false,
        ),
      changes: async (
        after: number | bigint,
        options: { maxCommits?: number; maxQuads?: number } & OperationOptions = {},
      ) => {
        const p = await call<any>(
          'history.changes',
          { ...options, after: unsigned(after) },
          options,
          false,
        );
        for (const c of p.commits)
          for (const change of c.changes) change.quad = decodeTerm(change.quad);
        return p as ChangePage;
      },
      diff: async (
        from: string | number | bigint,
        to: string | number | bigint = 'head',
        options: OperationOptions = {},
      ) => {
        const p = await call<{ changes: any[] }>(
          'history.diff',
          { from: at(from), to: at(to) },
          options,
          false,
        );
        return p.changes.map((c) => ({ ...c, quad: decodeTerm(c.quad) })) as Change[];
      },
      prune: (o?: UpdateOptions) => call<bigint>('history.prune', {}, o, true),
    };
    this.settings = {
      aggregateErrors: querySetting(call, 'aggregateErrors', aggregateSetting),
      describe: querySetting<DescribeOptions>(call, 'describe', describeOptions),
      compaction: setting(call, 'compaction'),
      quota: {
        get: (o?: OperationOptions) => call<Configuration>('settings.quota.get', {}, o, false),
        set: (maxBytes: number | bigint, o?: UpdateOptions) =>
          call<Configuration>('settings.quota.set', { maxBytes: unsigned(maxBytes) }, o, true),
        reset: (o?: UpdateOptions) => call<Configuration>('settings.quota.reset', {}, o, true),
      },
      retention: setting(call, 'retention'),
      changeLog: setting(call, 'changeLog'),
    };
    // the members of a read the native call takes; options such as `signal` stay out
    const ontologyArgs = (
      o: OntologyAxiomQuery & {
        limit?: number;
        offset?: number;
        profiles?: string[];
        maxViolations?: number;
      },
    ) => ({
      graph: o.graph,
      imports: o.imports,
      mode: o.mode,
      at: o.at === undefined || typeof o.at === 'string' ? o.at : unsigned(o.at),
      inferences: o.inferences,
      classification: o.classification,
      elOnly: o.elOnly,
      resultId: o.resultId,
      type: Array.isArray(o.type) ? o.type.join(',') : o.type,
      about: o.about,
      assertions: o.assertions,
      limit: o.limit,
      offset: o.offset,
      profiles: o.profiles,
      maxViolations: o.maxViolations,
    });
    // the members that name a read
    const readSelection = (o: OntologyRead) => ({
      graph: o.graph,
      imports: o.imports,
      mode: o.mode,
      at: o.at === undefined || typeof o.at === 'string' ? o.at : unsigned(o.at),
      inferences: o.inferences,
    });
    // what an edit or a diff reads; `at` and `inferences` go on, for the native call to refuse
    const writeSelection = (o: OntologySelection) => {
      const { at, inferences } = o as OntologyRead;
      return {
        graph: o.graph,
        imports: o.imports,
        mode: o.mode,
        at: at === undefined || typeof at === 'string' ? at : unsigned(at),
        inferences,
      };
    };
    // A fetching read takes the writer permit. Derive this from the wire
    // arguments, since only the first batch of an iterator may fetch.
    const readOntology = <T>(op: string, args: Configuration, options: OperationOptions) =>
      call<T>(op, args, options, args.imports === 'fetch');
    this.ontology = {
      /** Read kept state only. A miss never starts classification. Continuations
       * require the returned resultId and exact commit as at. Pass assertions: true
       * to read the result of classification with assertions. */
      keptClassification: (
        o: Omit<OntologyRead, 'inferences'> &
          OperationOptions & {
            part?: ClassificationPart;
            about?: string;
            resultId?: string;
            offset?: number;
            limit?: number;
            lang?: string | string[];
            assertions?: boolean;
            elOnly?: boolean;
          } = {},
      ) => {
        if ((o as OntologyRead).inferences)
          throw new TypeError('Kept classification reads asserted inputs.');
        const { inferences: _inferences, ...selection } = readSelection(o);
        return readOntology<KeptClassification>(
          'ontology.keptClassification',
          {
            ...selection,
            part: o.part,
            about: o.about,
            resultId: o.resultId,
            offset: o.offset,
            limit: o.limit,
            lang: o.lang,
            assertions: o.assertions,
            elOnly: o.elOnly,
          },
          o,
        );
      },
      /** The header, the counts of entities and axioms, the graphs read and the diagnostics. */
      summary: (o: OntologyRead & OperationOptions = {}) =>
        readOntology<OntologySummary>('ontology.summary', ontologyArgs(o), o),
      /** One page of the axioms (`limit` and `offset`), as `GET /$/ontology/{ds}/axioms` lists them. */
      axiomPage: <
        T extends OntologyAxiomQuery & OperationOptions & { limit?: number; offset?: number } = {},
      >(
        o: T = {} as T,
      ) =>
        readOntology<T extends { classification: 'kept' } ? KeptAxiomPage : OntologyAxiomPage>(
          'ontology.axioms',
          ontologyArgs(o),
          o,
        ),
      /**
       * The axioms, read in batches of `batch` (1,000 by default) from the commit of the first
       * batch, so that a commit made meanwhile does not mix into the listing. `timeout`
       * bounds the whole listing, from the first batch on.
       */
      axioms: (
        o: OntologyAxiomQuery & OperationOptions & { batch?: number } = {},
      ): AsyncIterable<OntologyAxiom> => {
        const { batch = 1000, timeout, ...rest } = o;
        return {
          [Symbol.asyncIterator]: async function* () {
            let offset = 0;
            let at = rest.at;
            let imports = rest.imports;
            const end = timeout === undefined ? undefined : Date.now() + timeout;
            for (;;) {
              const left = end === undefined ? undefined : end - Date.now();
              if (left !== undefined && left <= 0) throw new QueryTimeoutError();
              const page = await readOntology<OntologyAxiomPage | KeptAxiomPage>(
                'ontology.axioms',
                ontologyArgs({ ...rest, imports, at, limit: batch, offset }),
                { ...rest, timeout: left },
              );
              // the later batches read the commit the first one read, whatever `at` named
              at = 'commit:' + page.commit.toString();
              if (imports === 'fetch') imports = true;
              if ('source' in page) {
                if (page.status !== 'available' || !page.result || !page.axioms)
                  throw new Error('Kept classification is ' + page.status);
                rest.resultId = page.result.resultId;
              }
              if (page.axioms) yield* page.axioms;
              if (page.next === null || page.next === undefined) return;
              offset = Number(page.next);
            }
          },
        };
      },
      /** One page of the entities of the kinds in `kind` (all kinds by default). */
      entities: (
        o: OntologyRead &
          OperationOptions & { kind?: string | string[]; limit?: number; offset?: number } = {},
      ) =>
        readOntology<OntologyEntityPage>(
          'ontology.entities',
          {
            ...readSelection(o),
            kind: Array.isArray(o.kind) ? o.kind.join(',') : o.kind,
            limit: o.limit,
            offset: o.offset,
          },
          o,
        ),
      /**
       * What the ontology says about the entity `iri`: its kinds, labels and annotations,
       * and for each kind its superclasses, domains, ranges, types and the other accessors.
       * With `assertions`, the instances, types and property assertions the store holds too,
       * at most `limit` of each. An IRI the ontology does not have as an entity is a
       * not-found error.
       */
      entity: (
        iri: string | { termType: 'NamedNode'; value: string },
        o: OntologyRead &
          KeptSelector &
          OperationOptions & { kind?: string; assertions?: boolean; limit?: number } = {},
      ) =>
        readOntology<OntologyEntity>(
          'ontology.entity',
          {
            ...readSelection(o),
            classification: o.classification,
            elOnly: o.elOnly,
            resultId: o.resultId,
            iri: typeof iri === 'string' ? iri : iri.value,
            kind: o.kind,
            assertions: o.assertions,
            limit: o.limit,
          },
          o,
        ),
      /**
       * Search the entities by label, synonym, short form and definition, with typos
       * tolerated, ranked as `GET /$/ontology/{ds}/search` ranks them. `lang` lists the
       * preferred languages, most preferred first.
       */
      search: (
        q: string,
        o: OntologyRead &
          OperationOptions & {
            kind?: string | string[];
            lang?: string | string[];
            limit?: number;
            offset?: number;
            fuzzy?: boolean;
            definitions?: boolean;
          } = {},
      ) =>
        readOntology<OntologySearchPage>(
          'ontology.search',
          {
            ...readSelection(o),
            q,
            kind: Array.isArray(o.kind) ? o.kind.join(',') : o.kind,
            lang: Array.isArray(o.lang) ? o.lang.join(',') : o.lang,
            limit: o.limit,
            offset: o.offset,
            fuzzy: o.fuzzy,
            definitions: o.definitions,
          },
          o,
        ),
      /**
       * One level of the class, property or concept hierarchy, read from the store's
       * indexes without reading the whole ontology: the children of `iri`, or the roots
       * when it is absent, a page at a time, and its ancestors with `ancestors`.
       */
      hierarchy: (
        o: OntologyMaterializedRead &
          OperationOptions & {
            iri?: string | { termType: 'NamedNode'; value: string };
            kind?: 'class' | 'objectProperty' | 'dataProperty' | 'annotationProperty' | 'concept';
            ancestors?: boolean;
            scheme?: string | { termType: 'NamedNode'; value: string };
            deprecated?: boolean;
            lang?: string | string[];
            limit?: number;
            offset?: number;
            after?: string;
          } = {},
      ) =>
        readOntology<OntologyHierarchy>(
          'ontology.hierarchy',
          {
            ...readSelection(o),
            sourceId: o.sourceId,
            iri: o.iri === undefined || typeof o.iri === 'string' ? o.iri : o.iri.value,
            kind: o.kind,
            ancestors: o.ancestors,
            scheme:
              o.scheme === undefined || typeof o.scheme === 'string' ? o.scheme : o.scheme.value,
            deprecated: o.deprecated,
            lang: Array.isArray(o.lang) ? o.lang.join(',') : o.lang,
            limit: o.limit,
            offset: o.offset,
            after: o.after,
          },
          o,
        ),
      /** Page type buckets, members of a type, Untyped members, or locate one individual. */
      individuals: (
        o: OntologyMaterializedRead &
          OperationOptions & {
            type?: string | { termType: 'NamedNode'; value: string };
            untyped?: boolean;
            iri?: string | { termType: 'NamedNode'; value: string };
            after?: string;
            limit?: number;
            lang?: string | string[];
          } = {},
      ) =>
        readOntology<OntologyIndividuals>(
          'ontology.individuals',
          {
            ...readSelection(o),
            sourceId: o.sourceId,
            type: o.type === undefined || typeof o.type === 'string' ? o.type : o.type.value,
            untyped: o.untyped,
            iri: o.iri === undefined || typeof o.iri === 'string' ? o.iri : o.iri.value,
            after: o.after,
            limit: o.limit,
            lang: Array.isArray(o.lang) ? o.lang.join(',') : o.lang,
          },
          o,
        ),
      /**
       * What the graphs say about the entity `iri`, read without reading the whole
       * ontology: its statements, the axioms they map to, the axioms of other entities
       * that mention it, the statements that point at it, and the names of every IRI used.
       */
      term: (
        iri: string | { termType: 'NamedNode'; value: string },
        o: OntologyMaterializedRead &
          OperationOptions & {
            mentions?: number;
            incoming?: number;
            lang?: string | string[];
          } = {},
      ) =>
        readOntology<OntologyTerm>(
          'ontology.term',
          {
            ...readSelection(o),
            sourceId: o.sourceId,
            iri: typeof iri === 'string' ? iri : iri.value,
            mentions: o.mentions,
            incoming: o.incoming,
            lang: Array.isArray(o.lang) ? o.lang.join(',') : o.lang,
          },
          o,
        ),
      /** One report per profile (`el`, `ql`, `rl`, `dl`; `dl` by default). */
      check: (
        o: OntologyRead &
          OperationOptions & {
            profiles?: string[];
            assertions?: boolean;
            maxViolations?: number;
          } = {},
      ) => readOntology<OntologyCheck>('ontology.check', ontologyArgs(o), o),
      /** Add and remove axioms in one commit. */
      edit: (
        change: {
          add?: AxiomInput[];
          remove?: AxiomInput[];
          declare?: boolean;
          target?: OntologyGraph;
          message?: string;
        },
        o: OntologySelection & UpdateOptions = {},
      ) => {
        return call<OntologyEdit>('ontology.edit', { ...writeSelection(o), ...change }, o, true);
      },
      /** Remove an entity: its declarations, the axioms that mention it and the assertions about it. */
      removeEntity: (
        iri: string,
        o: OntologySelection & UpdateOptions & { message?: string } = {},
      ) => {
        return call<OntologyEdit>(
          'ontology.removeEntity',
          { ...writeSelection(o), iri, message: o.message },
          o,
          true,
        );
      },
      /** The axioms that differ between two states (`to` is the head by default). */
      diff: (
        from: string | number | bigint,
        o: OntologySelection &
          OperationOptions & {
            to?: string | number | bigint;
            assertions?: boolean;
            limit?: number;
          } = {},
      ) => {
        const { to, assertions, limit } = o;
        return call<OntologyDiff>(
          'ontology.diff',
          {
            ...writeSelection(o),
            from: typeof from === 'string' ? from : unsigned(from),
            to: to === undefined || typeof to === 'string' ? to : unsigned(to),
            assertions,
            limit,
          },
          o,
          false,
        );
      },
      /**
       * Classify by OWL 2 EL (spec F24): consistency, the unsatisfiable classes, the axioms
       * left out or used in part, one class (`about`) and the taxonomy's nodes (`nodes`,
       * `limit` from `offset`). `target` writes the taxonomy to that named graph in one commit.
       * `partial` answers what a classification run at any tier (EL, Horn, or disjunctive)
       * proved when its deadline or cancellation stops it after saturation begins, with
       * `partial` true, the `incomplete` classes and the `consistency`.
       */
      classify: <P extends 'frame' | undefined = undefined>(
        o: OntologySelection &
          UpdateOptions & {
            at?: string | number | bigint;
            /** classify with the assertions the store holds, the default; false classifies the terminology alone */
            assertions?: boolean;
            /** classify by the OWL 2 EL rules alone, as ELK does */
            elOnly?: boolean;
            about?: string;
            nodes?: boolean;
            limit?: number;
            offset?: number;
            threads?: number;
            target?: OntologyGraph;
            message?: string;
            /** answer what a classification run at any tier proved when `timeout` or `signal` stops it */
            partial?: boolean;
            /**
             * refuse with `UnsupportedError`, whose `details.code` is
             * `classification-incomplete`, when the classifier would leave an axiom out
             */
            strict?: boolean;
            /** the expansion strategy of the disjunctive rules */
            expansion?: 'cautious' | 'eager';
            projection?: P;
            lang?: string | string[];
          } = {},
      ) =>
        call<P extends 'frame' ? OntologyFrameClassification : OntologyClassification>(
          'ontology.classify',
          {
            graph: o.graph,
            imports: o.imports,
            mode: o.mode,
            at: o.at === undefined || typeof o.at === 'string' ? o.at : unsigned(o.at),
            assertions: o.assertions,
            elOnly: o.elOnly,
            about: o.about,
            nodes: o.nodes,
            limit: o.limit,
            offset: o.offset,
            threads: o.threads,
            target: o.target,
            message: o.message,
            partial: o.partial,
            strict: o.strict,
            expansion: o.expansion,
            projection: o.projection,
            lang: o.lang,
          },
          o,
          o.target !== undefined,
        ),
      /**
       * Read Manchester text against the ontology's names and labels as `as`
       * (`classExpression` by default). Text that does not read throws an
       * `InvalidInputError` whose details carry the reason, the span in UTF-16 code
       * units and the candidates of an ambiguous name.
       */
      parse: (text: string, o: OntologySelection & OperationOptions & { as?: ManchesterAs } = {}) =>
        call<ManchesterParsed>(
          'ontology.parse',
          { graph: o.graph, imports: o.imports, mode: o.mode, text, as: o.as },
          o,
          false,
        ),
      /**
       * A DL query (spec U12): the equivalents, superclasses, subclasses and instances
       * of a class expression in Manchester syntax, functional-style syntax
       * (`syntax: 'functional'`) or the JSON form. The EL classifier answers inside
       * OWL 2 EL and the RL rules outside it, and `reasoning` names the engine used.
       */
      dlQuery: (
        expression: string | Record<string, unknown>,
        o: OntologySelection &
          OperationOptions & {
            syntax?: 'manchester' | 'functional';
            reasoning?: 'auto' | 'el' | 'rl';
            /** classify by the OWL 2 EL rules alone, as ELK does */
            elOnly?: boolean;
            answers?: DlAnswer[];
            limit?: number;
            threads?: number;
            maxDerived?: number;
          } = {},
      ) =>
        call<DlQueryAnswer>(
          'ontology.dlQuery',
          {
            graph: o.graph,
            imports: o.imports,
            mode: o.mode,
            expression,
            syntax: o.syntax,
            reasoning: o.reasoning,
            elOnly: o.elOnly,
            answers: o.answers,
            limit: o.limit,
            threads: o.threads,
            maxDerived: o.maxDerived,
          },
          o,
          false,
        ),
    };
    this.mappings = {
      list: (o?: OperationOptions) => call<Configuration[]>('mappings.list', {}, o, false),
      get: (name: string, version?: number | bigint, o?: OperationOptions) =>
        call<Configuration | null>(
          'mappings.get',
          { name, version: version === undefined ? undefined : unsigned(version) },
          o,
          false,
        ),
      versions: (name: string, o?: OperationOptions) =>
        call<Configuration[] | null>('mappings.versions', { name }, o, false),
      lastRun: (name: string, o?: OperationOptions) =>
        call<Configuration | null>('mappings.lastRun', { name }, o, false),
      put: (
        name: string,
        text: string,
        options: UpdateOptions & {
          kind?: string;
          description?: string;
          author?: string;
          message?: string;
          ifVersion?: number | bigint;
        } = {},
      ) =>
        call<Configuration>(
          'mappings.put',
          {
            ...options,
            name,
            text,
            ifVersion: options.ifVersion === undefined ? undefined : unsigned(options.ifVersion),
          },
          options,
          true,
        ),
      delete: (name: string, options: UpdateOptions & { ifVersion?: number | bigint } = {}) =>
        call<boolean>(
          'mappings.delete',
          {
            name,
            ifVersion: options.ifVersion === undefined ? undefined : unsigned(options.ifVersion),
          },
          options,
          true,
        ),
      run: (name: string, options: MappingRunOptions = {}) =>
        call<MappingRun>(
          'mappings.run',
          {
            ...options,
            name,
            version: options.version === undefined ? undefined : unsigned(options.version),
          },
          options,
          true,
        ),
    };
    this.jobs = {
      settings: (o?: OperationOptions) => call<Configuration>('jobs.settings', {}, o, false),
      configure: (settings: Configuration, o?: OperationOptions) =>
        call<Configuration>('jobs.configure', { settings }, o, true),
      submit: (
        definition: string,
        payload: unknown,
        idempotencyKey: string,
        o?: OperationOptions & {
          checkpoint?: string;
          inputs?: { branchId: string; seq: number }[];
          message?: string;
        },
      ) =>
        call<{ run: string; version: bigint; commit: bigint; replayed: boolean; state: string }>(
          'jobs.submit',
          {
            definition,
            payload,
            idempotencyKey,
            checkpoint: o?.checkpoint,
            inputs: o?.inputs,
            message: o?.message,
          },
          o,
          true,
        ),
      list: (
        filter: {
          definition?: string;
          state?: string;
          limit?: number;
          cursor?: number | bigint;
        } = {},
        o?: OperationOptions,
      ) => call<{ runs: Configuration[]; nextCursor?: bigint }>('jobs.list', filter, o, false),
      get: (run: string, o?: OperationOptions) =>
        call<Configuration | null>('jobs.get', { run }, o, false),
      cancel: (run: string, o?: OperationOptions) =>
        call<Configuration>('jobs.cancel', { run }, o, true),
      retry: (run: string, idempotencyKey: string, o?: OperationOptions) =>
        call<Configuration>('jobs.retry', { run, idempotencyKey }, o, true),
      /** Lease one eligible run of a `quads` definition, or resolve to `null`. */
      claim: (definitions: string[] = [], o?: OperationOptions) =>
        call<JobLease | null>('jobs.claim', { definitions }, o, true),
      renew: (
        run: string,
        token: string,
        o?: OperationOptions & { extendMs?: number; expectedVersion?: number | bigint },
      ) =>
        call<{ run: string; version: bigint; leaseExpiresMs: number }>(
          'jobs.renew',
          {
            run,
            token,
            extendMs: o?.extendMs === undefined ? undefined : unsigned(o.extendMs, 'extendMs'),
            expectedVersion: jobVersion(o?.expectedVersion),
          },
          o,
          true,
        ),
      /**
       * Commit a run's N-Quads lines, checkpoint and outbox deliveries. Repeating the call
       * with the same operation UUID returns the original receipt.
       */
      publish: (run: string, token: string, publication: JobPublication, o?: OperationOptions) =>
        call<JobPublished>(
          'jobs.publish',
          {
            operation: publication.operation,
            insert: publication.insert,
            delete: publication.delete,
            checkpoint: publication.checkpoint,
            message: publication.message,
            deliveries: publication.deliveries,
            expectedVersion: jobVersion(publication.expectedVersion),
            run,
            token,
          },
          o,
          true,
        ),
      fail: (run: string, token: string, failure: JobFailure, o?: OperationOptions) =>
        call<Configuration>(
          'jobs.fail',
          {
            reason: failure.reason,
            transient: failure.transient,
            retryAfterMs:
              failure.retryAfterMs === undefined
                ? undefined
                : unsigned(failure.retryAfterMs, 'retryAfterMs'),
            expectedVersion: jobVersion(failure.expectedVersion),
            run,
            token,
          },
          o,
          true,
        ),
      /** Resume selected runs that a restore paused, or report the recovery. */
      resume: (runs: string[] = [], o?: OperationOptions) =>
        call<{ recovery: Configuration | null; resumed: string[] }>(
          'jobs.resume',
          { runs },
          o,
          true,
        ),
      /** Retry or discard a paused or dead-lettered delivery. */
      resolveDelivery: (id: string, decision: { discard: boolean }, o?: OperationOptions) =>
        call<Configuration>('jobs.resolveDelivery', { id, discard: decision.discard }, o, true),
      deliveries: (page: { after?: string; limit?: number } = {}, o?: OperationOptions) =>
        call<Configuration[]>('jobs.deliveries', page, o, false),
      recurring: (o?: OperationOptions) => call<Configuration[]>('jobs.recurring', {}, o, false),
      putRecurring: (name: string, definition: Configuration, o?: OperationOptions) =>
        call<Configuration>('jobs.putRecurring', { name, definition }, o, true),
      pauseRecurring: (name: string, paused: boolean, o?: OperationOptions) =>
        call<Configuration>('jobs.pauseRecurring', { name, paused }, o, true),
      deleteRecurring: (name: string, o?: OperationOptions) =>
        call<void>('jobs.deleteRecurring', { name }, o, true),
    };
    this.gate = {
      get: (branch: string, o?: OperationOptions) =>
        call<Configuration[]>('gate.get', { branch }, o, false),
      set: (branch: string, suites: string[], o?: OperationOptions) =>
        call<Configuration[]>('gate.set', { branch, suites }, o, true),
      runs: (
        branch: string,
        page: { after?: number | bigint; limit?: number } = {},
        o?: OperationOptions,
      ) =>
        call<{ branch: string; runs: Configuration[]; next: bigint | null }>(
          'gate.runs',
          { ...page, branch },
          o,
          false,
        ),
      merge: (override: Configuration, o?: OperationOptions) =>
        call<Configuration>('gate.merge', override, o, true),
    };
    this.views = {
      list: (o?: OperationOptions) => call<Configuration[]>('views.list', {}, o, false),
      get: (name: string, o?: OperationOptions) =>
        call<Configuration | null>('views.get', { name }, o, false),
      put: (name: string, definition: Configuration | string, o?: OperationOptions) =>
        call<Configuration>(
          'views.put',
          { name, definition: typeof definition === 'string' ? { query: definition } : definition },
          o,
          true,
        ),
      delete: (name: string, o?: OperationOptions) =>
        call<boolean>('views.delete', { name }, o, true),
      deleteWithGraph: (name: string, o?: OperationOptions) =>
        call<boolean>('views.delete', { name, dropGraph: true }, o, true),
      graphs: (o?: OperationOptions) =>
        call<{ graph: string; view?: string; undeclassified: boolean }[]>(
          'views.graphs',
          {},
          o,
          false,
        ),
      declassifyGraph: (graph: string, o?: OperationOptions) =>
        call<boolean>('views.declassifyGraph', { graph }, o, true),
      rebuild: (name: string, o?: OperationOptions) =>
        call<void>('views.rebuild', { name }, o, true),
      waitBuilt: (name: string, timeoutMs = 60000, o?: OperationOptions) =>
        call<Configuration>('views.waitBuilt', { name, timeoutMs }, o, false),
      explain: (query: string, o?: OperationOptions) =>
        call<Configuration>('views.explain', { query }, o, false),
      read: (name: string, o?: OperationOptions) =>
        call<{ columns: string[]; commit: bigint; rows: ViewRow[] }>(
          'views.read',
          { name },
          o,
          false,
        ),
    };
    this.queries = {
      update: (
        name: string,
        params: Configuration = {},
        o: OperationOptions & { version?: number | bigint } = {},
      ) => call<Configuration>('queries.update', { name, params, version: o.version }, o, true),
      run: (
        name: string,
        params: Configuration = {},
        options: import('@sparkles-rdf/common').QueryOptions & { version?: number | bigint } = {},
      ) => runQuery(name, params, options),
      list: (o?: OperationOptions) => call<[string, Configuration][]>('queries.list', {}, o, false),
      get: (name: string, version?: number | bigint, o?: OperationOptions) =>
        call<Configuration | null>(
          'queries.get',
          { name, version: version === undefined ? undefined : unsigned(version) },
          o,
          false,
        ),
      versions: (name: string, o?: OperationOptions) =>
        call<Configuration[] | null>('queries.versions', { name }, o, false),
      put: (
        name: string,
        definition: Configuration,
        options: UpdateOptions & { author?: string; ifVersion?: number | bigint } = {},
      ) =>
        call<Configuration>(
          'queries.put',
          {
            author: options.author,
            message: options.message,
            name,
            definition,
            ifVersion: options.ifVersion === undefined ? undefined : unsigned(options.ifVersion),
          },
          options,
          true,
        ),
      delete: (name: string, options: UpdateOptions & { ifVersion?: number | bigint } = {}) =>
        call<boolean>(
          'queries.delete',
          {
            name,
            ifVersion: options.ifVersion === undefined ? undefined : unsigned(options.ifVersion),
          },
          options,
          true,
        ),
    };
    const unsignedRevision = (v: number | bigint | undefined) =>
      v === undefined ? undefined : unsigned(v);
    this.algorithms = {
      projections: {
        list: (o?: OperationOptions) =>
          call<{ name: string; stored: Configuration }[]>('algo.projections.list', {}, o, false),
        get: (name: string, o?: OperationOptions) =>
          call<Configuration | null>('algo.projections.get', { name }, o, false),
        put: (
          name: string,
          definition: Configuration,
          options: UpdateOptions & { author?: string; ifRevision?: number | bigint } = {},
        ) =>
          call<{ stored: Configuration; created: boolean }>(
            'algo.projections.put',
            {
              name,
              definition,
              author: options.author,
              ifRevision: unsignedRevision(options.ifRevision),
            },
            options,
            true,
          ),
        delete: (name: string, options: UpdateOptions & { ifRevision?: number | bigint } = {}) =>
          call<boolean>(
            'algo.projections.delete',
            { name, ifRevision: unsignedRevision(options.ifRevision) },
            options,
            true,
          ),
      },
      queryText: (request: Configuration, summary = false, o?: OperationOptions) =>
        call<string>('algo.queryText', { request, summary }, o, false),
      stats: (
        request: Configuration,
        o?: OperationOptions &
          Pick<QueryOptions, 'at' | 'includeInferred' | 'inference' | 'maxMemoryBytes'>,
      ) => call<Configuration>('algo.stats', { request }, o, false),
      runWrite: (request: Configuration, options: UpdateOptions & { author?: string } = {}) =>
        call<Configuration>('algo.runWrite', { request, author: options.author }, options, true),
    };
    this.graph = {
      groups: (request: GroupsRequest, options: GroupsOptions = {}) =>
        call<GroupsAnswer>(
          'graph.groups',
          {
            request: {
              ...request,
              at:
                request.at instanceof Date
                  ? 'time:' + request.at.toISOString()
                  : typeof request.at === 'number' || typeof request.at === 'bigint'
                    ? 'commit:' + unsigned(request.at, 'at')
                    : request.at,
            },
          },
          options,
          false,
        ),
    };
    this.branches = {
      commitGraph: (
        options: OperationOptions & { branches?: string[]; before?: string; limit?: number } = {},
      ) => call<Configuration>('branches.commitGraph', { ...options }, options, false),
      list: (o?: OperationOptions) => call<BranchInfo[]>('branches.list', {}, o, false),
      get: (name: string, o?: OperationOptions) =>
        call<BranchInfo>('branches.get', { name }, o, false),
      open: getBranch,
      create: (
        name: string,
        options: UpdateOptions & {
          from?: string;
          at?: string | number | bigint;
          protected?: boolean;
          note?: string;
        } = {},
      ) =>
        call<BranchInfo>(
          'branches.create',
          { ...options, name, at: at(options.at) },
          options,
          true,
        ),
      delete: (
        name: string,
        options: UpdateOptions & { force?: boolean; reparent?: boolean } = {},
      ) => call<void>('branches.delete', { ...options, name }, options, true),
      rename: (name: string, to: string, o?: UpdateOptions) =>
        call<BranchInfo>('branches.rename', { name, to }, o, true),
      protect: (name: string, protect = true, o?: UpdateOptions) =>
        call<BranchInfo>('branches.protect', { name, protected: protect }, o, true),
      note: (name: string, note: string | null, o?: UpdateOptions) =>
        call<BranchInfo>('branches.note', { name, note }, o, true),
      relink: (name: string, o?: UpdateOptions) =>
        call<RelinkResult>('branches.relink', { name }, o, true),
      merge: (source: string, target = 'main', options: Configuration & UpdateOptions = {}) =>
        call<MergeResult>('branches.merge', { ...options, source, target }, options, true),
      previewMerge: (
        source: string,
        target = 'main',
        options: Configuration & UpdateOptions = {},
      ) =>
        call<Configuration>('branches.previewMerge', { ...options, source, target }, options, true),
      revert: (branch: string, commit: number | bigint, o: UpdateOptions = {}) =>
        call<MergeResult>('branches.revert', { branch, commit: unsigned(commit) }, o, true),
      previewRevert: (branch: string, commit: number | bigint, o: UpdateOptions = {}) =>
        call<Configuration>(
          'branches.previewRevert',
          { branch, commit: unsigned(commit) },
          o,
          true,
        ),
      cherryPick: (
        source: string,
        commit: number | bigint,
        target = 'main',
        o: UpdateOptions = {},
      ) =>
        call<MergeResult>(
          'branches.cherryPick',
          { source, target, commit: unsigned(commit) },
          o,
          true,
        ),
      previewCherryPick: (
        source: string,
        commit: number | bigint,
        target = 'main',
        o: UpdateOptions = {},
      ) =>
        call<Configuration>(
          'branches.previewCherryPick',
          { source, target, commit: unsigned(commit) },
          o,
          true,
        ),
      exempt: {
        get: (o?: OperationOptions) => call<string[]>('branches.exempt.get', {}, o, false),
        set: (predicates: string[], o?: UpdateOptions) =>
          call<string[]>('branches.exempt.set', { predicates }, o, true),
      },
    };
    const index = (name: string) => ({
      status: (o?: OperationOptions) =>
        call<Configuration | null>(`indexes.${name}.status`, {}, o, false),
      enable: (config: Configuration = {}, o?: UpdateOptions) =>
        call<Configuration>(`indexes.${name}.enable`, config, o, true),
      disable: (o?: UpdateOptions) => call<void>(`indexes.${name}.disable`, {}, o, true),
      rebuild: (o?: UpdateOptions) => call<Configuration>(`indexes.${name}.rebuild`, {}, o, true),
    });
    this.indexes = {
      text: {
        ...index('text'),
        search: (
          query: string,
          options: OperationOptions & { limit?: number; lang?: string; highlight?: boolean } = {},
        ) => call<Configuration>('indexes.text.search', { ...options, query }, options, false),
      },
      geo: {
        ...index('geo'),
        features: (
          bbox: [number, number, number, number],
          options: OperationOptions & {
            graph?: string;
            predicate?: string;
            limit?: number;
            tolerance?: number;
          } = {},
        ) => call<Configuration>('indexes.geo.features', { ...options, bbox }, options, false),
      },
      vector: {
        recall: (
          name: string,
          options: OperationOptions & { samples?: number; k?: number; ef?: number } = {},
        ) => call<Configuration>('indexes.vector.recall', { name, ...options }, options, false),
        projection: (
          name: string,
          options: OperationOptions & {
            method?: 'pca' | 'neighbours';
            sample?: number;
            seed?: number;
            iterations?: number;
          } = {},
        ) => call<Configuration>('indexes.vector.projection', { name, ...options }, options, false),
        reembed: (name: string, o?: UpdateOptions) =>
          call<void>('indexes.vector.reembed', { name }, o, true),
        /** Executes embedding work until idle; waitMs bounds the engine worker. */
        embedUntilIdle: (waitMs = 30000) => {
          if (!Number.isSafeInteger(waitMs) || waitMs <= 0 || waitMs > 600000)
            throw new RangeError('waitMs must be in 1..600000');
          return call<void>('indexes.vector.embedUntilIdle', { waitMs }, {}, true);
        },
        list: (o?: OperationOptions) => call<Configuration[]>('indexes.vector.list', {}, o, false),
        get: (name: string, o?: OperationOptions) =>
          call<Configuration | null>('indexes.vector.get', { name }, o, false),
        put: (name: string, config: Configuration, o?: UpdateOptions) =>
          call<boolean>('indexes.vector.put', { name, config }, o, true),
        drop: (name: string, o?: UpdateOptions) =>
          call<void>('indexes.vector.drop', { name }, o, true),
        rebuild: (name: string, o?: UpdateOptions) =>
          call<void>('indexes.vector.rebuild', { name }, o, true),
        wait: (name: string, o?: UpdateOptions) =>
          call<Configuration | null>('indexes.vector.wait', { name }, o, false),
      },
    };
    this.reasoning = {
      querySetting: (o?: OperationOptions) =>
        call<InferencePolicy | null>('reasoning.query.get', {}, o, false),
      /** Replace the saved policy, or clear it with null. */
      setQuerySetting: (setting: InferencePolicy | null, o?: OperationOptions) =>
        call<void>('reasoning.query.set', { setting }, o, true),
      diagnostics: (
        options: OperationOptions & {
          checks?: string[];
          graphs?: string[];
          limit?: number;
          inferences?: boolean;
          justify?: boolean;
          maxChecks?: number;
          maxMemory?: number;
        } = {},
      ) => call<Configuration>('reasoning.diagnostics', { ...options }, options, false),
      /** Inferred additions and removals under one program, without writing. */
      diff: (from: string, to = 'head', options: OperationOptions & Configuration = {}) =>
        call<Configuration>('reasoning.diff', { ...options, from, to }, options, false),
      /** Minimal asserted supports for a finding, a class, or all relevant classes. */
      justify: (
        target: { finding?: Configuration; class?: string; classes?: 'all' },
        options: OperationOptions & Configuration = {},
      ) => call<Configuration>('reasoning.justify', { ...options, ...target }, options, false),
      /** Why the dataset entails a triple, given in Turtle with the dataset's prefixes: derivation trees, or `entailed: false`. */
      explain: (
        triple: string,
        options: OperationOptions & {
          mode?: 'why' | 'whyNot';
          source?: 'materialized' | 'demand';
          profile?: string;
          maxTrees?: number;
          maxDepth?: number;
          maxMissing?: number;
          maxHypotheses?: number;
        } = {},
      ) => call<Configuration>('reasoning.explain', { triple, ...options }, options, false),
      status: (o?: OperationOptions) =>
        call<Configuration | null>('reasoning.status', {}, o, false),
      /** `maxInferred` is the derived triples a run may produce before it fails: 50 million by default, 0 for no limit. */
      run: (
        options: UpdateOptions & {
          profile?: string;
          incremental?: boolean;
          maxInferred?: number;
        } = {},
      ) => call<Configuration>('reasoning.run', { profile: 'rdfs', ...options }, options, true),
      clear: (o?: UpdateOptions) => call<bigint>('reasoning.clear', {}, o, true),
      rdfs: {
        get: (o?: OperationOptions) =>
          call<{ enabled: boolean }>('reasoning.rdfs.get', {}, o, false),
        set: (graph: string, o?: UpdateOptions) =>
          call<void>('reasoning.rdfs.set', { graph }, o, true),
        reset: (o?: UpdateOptions) => call<void>('reasoning.rdfs.reset', {}, o, true),
      },
    };
    this.validation = {
      shacl: (
        shapes: string,
        options: OperationOptions & { format?: string; baseIri?: string } = {},
      ) =>
        call<ValidationReport>(
          'validation.shacl',
          { format: 'ttl', ...options, shapes },
          options,
          false,
        ),
      shex: (schema: string, shapeMap: string, o?: OperationOptions) =>
        call<ValidationReport>('validation.shex', { schema, shapeMap }, o, false),
      guard: {
        get: (o?: OperationOptions) =>
          call<Configuration | null>('validation.guard.get', {}, o, false),
        setShacl: (config: Configuration, o?: UpdateOptions) =>
          call<GuardOutcome>('validation.guard.setShacl', config, o, true),
        setShex: (config: Configuration, o?: UpdateOptions) =>
          call<GuardOutcome>('validation.guard.setShex', config, o, true),
        reset: (o?: UpdateOptions) => call<void>('validation.guard.reset', {}, o, true),
      },
    };
    const memoryArgs = (request: Configuration) => {
      const args = { ...request };
      for (const key of ['ifHead', 'atCommit']) {
        if (key in args) args[key] = evOptU64(args[key], key);
      }
      return args;
    };
    this.agentMemory = {
      recall: (request: MemoryRead & { query?: string; seeds?: string[] }, o?: OperationOptions) =>
        call<
          MemoryResult & {
            entities: (Configuration & { facts: Configuration[] })[];
            citations: Configuration[];
            truncated: boolean;
          }
        >('memory.recall', memoryArgs(request), o, false),
      linkEntities: (
        request: MemoryRead & { mentions: { text: string; types?: string[]; context?: string }[] },
        o?: OperationOptions,
      ) =>
        call<
          MemoryResult & {
            mentions: { text: string; verdict: string; candidates: Configuration[] }[];
          }
        >('memory.linkEntities', memoryArgs(request), o, false),
      entityTimeline: (request: MemoryTimeline, o?: OperationOptions) =>
        call<
          MemoryResult & {
            entity: string;
            claims: boolean;
            truncated: boolean;
            entries: (Configuration & {
              kind: 'fact' | 'claim';
              s: string;
              p: string;
              o: string;
              graph: string;
              record: string;
              state: string;
            })[];
          }
        >('memory.entityTimeline', memoryArgs(request), o, false),
      shapeTemplate: (request: ShapeTemplateRequest = {}, o?: OperationOptions) =>
        call<
          MemoryResult & {
            classes?: string[];
            schema?: Configuration;
            assertion?: MemoryAssertion;
            example?: MemoryAssertion;
          }
        >('memory.shapeTemplate', request, o, false),
      assertFacts: (request: MemoryAssertion, o?: OperationOptions) =>
        call<
          Configuration & { committed: boolean; head: bigint; commit?: bigint; activity: string }
        >('memory.assertFacts', memoryArgs(request), o, true),
    };
    this.evidence = {
      settings: () => call<EvidenceSettingsStatus>('evidence.settings', {}, undefined, false),
      configure: (settings: Configuration | string, o?: OperationOptions) =>
        call<EvidenceSettingsStatus>(
          'evidence.configure',
          (typeof settings === 'string'
            ? settings
            : settings === undefined
              ? 'null'
              : settings) as unknown as Configuration,
          o,
          true,
        ),
      detach: (graph: string) =>
        call<EvidenceSettingsStatus>('evidence.detach', { graph }, undefined, true),
      holds: async (options: { onBranch?: string; after?: string; limit?: number } = {}) => {
        supportedOptions('evidence.holds', options, ['onBranch', 'after', 'limit']);
        return call<EvidenceHoldsPage>(
          'evidence.holds',
          {
            onBranch: options.onBranch,
            after: options.after,
            limit: options.limit === undefined ? undefined : evU32(options.limit, 'limit'),
          },
          undefined,
          false,
        );
      },
      acquireHold: async (
        commits: { commit: number | bigint; branch?: string; branchId?: string }[],
        options: { id?: string } = {},
      ) => {
        supportedOptions('evidence.acquireHold', options, ['id']);
        return call<EvidenceHoldAcquired>(
          'evidence.acquireHold',
          {
            ...(options.id !== undefined ? { id: options.id } : {}),
            commits: validateHoldCommits(commits),
          },
          undefined,
          true,
        );
      },
      releaseHold: (id: string) => call<boolean>('evidence.releaseHold', { id }, undefined, true),
      resolve: async (
        references: Configuration[] | Configuration,
        options: EvidenceReadOptions = {},
      ) =>
        call<EvidenceResolveResult>(
          'evidence.resolve',
          {
            branch: options.branch,
            request: validateResolveRequest(
              Array.isArray(references) ? { references } : references,
            ),
          },
          options,
          false,
        ),
      projectValidity: async (request: Configuration, options: EvidenceReadOptions = {}) => {
        const candidate = request.candidate as Configuration | undefined;
        return call<EvidenceValidityResult>(
          'evidence.projectValidity',
          {
            branch: options.branch,
            request: {
              ...request,
              at: evAt(request.at),
              candidate: candidate && {
                ...candidate,
                version: evU64(candidate.version, 'version'),
              },
            },
          },
          options,
          false,
        );
      },
      propose: async (proposal: Configuration, options: EvidenceWriteOptions = {}) =>
        call<EvidenceProposeResult>(
          'evidence.propose',
          {
            branch: options.branch,
            principal: options.principal,
            author: options.author,
            request: validateProposeRequest(proposal),
          },
          options,
          true,
        ),
      review: async (review: Configuration, options: EvidenceWriteOptions = {}) =>
        call<EvidenceReviewResult>(
          'evidence.review',
          {
            branch: options.branch,
            principal: options.principal,
            author: options.author,
            request: validateReviewRequest(review),
          },
          options,
          true,
        ),
      withdraw: async (withdrawal: Configuration, options: EvidenceWriteOptions = {}) =>
        call<EvidenceWithdrawResult>(
          'evidence.withdraw',
          {
            branch: options.branch,
            principal: options.principal,
            author: options.author,
            request: validateWithdrawRequest(withdrawal),
          },
          options,
          true,
        ),
      claimStates: async (
        policy: string,
        claims: string[],
        options: EvidenceReadOptions & { at?: string | number | bigint } = {},
      ) =>
        call<EvidenceClaimStatesResult>(
          'evidence.claimStates',
          {
            branch: options.branch,
            at: options.at === undefined ? undefined : evAt(options.at),
            policy,
            claims,
          },
          options,
          false,
        ),
      resolveEntities: (policy: string, entities: string[], options: EvidenceReadOptions = {}) =>
        call<EvidenceEntitiesResult>(
          'evidence.resolveEntities',
          { branch: options.branch, policy, entities },
          options,
          false,
        ),
      findDependents: (
        changed: string[],
        options: EvidenceReadOptions & { transitive?: boolean } = {},
      ) =>
        call<EvidenceDependentsResult>(
          'evidence.findDependents',
          {
            branch: options.branch,
            changed,
            transitive: options.transitive ?? false,
          },
          options,
          false,
        ),
    };
  }
}
// Native numeric strings avoid lossy JSON parsing. Convert only numeric schema fields,
// leaving user literals, prefixes, notes and stored query text untouched.
const counts = new Set([
  'seq',
  'parent',
  'quads',
  'rows',
  'inserted',
  'deleted',
  'head',
  'after',
  'next',
  'added',
  'removed',
  'commit',
  'servedBy',
  'nextCursor',
  'firstCommit',
  'classifiedCommit',
  'producerCommit',
  'staleCommit',
  'baseSeq',
  'endSeq',
  'bytes',
  'cacheBytes',
  'hits',
  'misses',
  'materializations',
  'maxBytes',
  'usedBytes',
  'inferred',
  'version',
  'ifVersion',
  'minDeltaQuads',
  'maxDeltaQuads',
  'maxDeltaMb',
  'maxWalMb',
  'idleSeconds',
  'maxAgeSeconds',
  'minIntervalSeconds',
  'keepCommits',
  'keepAgeMs',
  'segmentBytes',
  'defaultMaxBytes',
  'bulkMaxQuads',
]);
const numbers = new Set([
  'createdMs',
  'expiresMs',
  'snapshots',
  'cacheEntries',
  'format',
  'dimension',
  'iterations',
  'millis',
  'limit',
  'reportLimit',
  'maxDepth',
  'version',
  'ifVersion',
]);
const evidenceCounts = new Set([...counts, 'revision', 'number', 'start', 'end']);

function jobVersion(value: number | bigint | undefined): string | undefined {
  return value === undefined ? undefined : unsigned(value, 'expectedVersion');
}
function evAt(value: unknown): string {
  if (typeof value === 'string') return value;
  return 'commit:' + evU64(value, 'at');
}
function evU64(value: unknown, name: string): string {
  if (typeof value !== 'number' && typeof value !== 'bigint')
    throw new InvalidInputError(`${name} must be a safe integer or bigint`);
  return unsigned(value, name);
}
function evOptU64(value: unknown, name: string): string | undefined | null {
  if (value === undefined || value === null) return value;
  return evU64(value, name);
}
function evU32(value: unknown, name: string): number {
  if (typeof value !== 'number' && typeof value !== 'bigint')
    throw new InvalidInputError(`${name} must be a safe integer or bigint`);
  const v = BigInt(unsigned(value, name));
  if (v > 0xffffffffn) throw new InvalidInputError(`${name} is outside u32`);
  return Number(v);
}
function validateStoredFact(sf: unknown, path: string): unknown {
  if (!sf || typeof sf !== 'object' || Array.isArray(sf)) return sf;
  const obj = sf as Configuration;
  if (!('commit' in obj)) return sf;
  return { ...obj, commit: evU64(obj.commit, `${path}.commit`) };
}
function validateHoldCommits(
  commits: { commit: number | bigint; branch?: string; branchId?: string }[],
): unknown {
  if (!Array.isArray(commits)) return commits;
  return commits.map((c, i) => {
    if (!c || typeof c !== 'object' || !('commit' in c)) return c;
    return { ...c, commit: evU64(c.commit, `commits[${i}].commit`) };
  });
}
function validateResolveRequest(req: Configuration): Configuration {
  if (!req || typeof req !== 'object' || Array.isArray(req)) return req;
  if (!Array.isArray(req.references)) return req;
  return {
    ...req,
    references: req.references.map((r, i) => {
      if (!r || typeof r !== 'object' || !('storedFact' in r)) return r;
      const obj = r as Configuration;
      return {
        ...obj,
        storedFact: validateStoredFact(obj.storedFact, `references[${i}].storedFact`),
      };
    }),
  };
}
function validateProposeRequest(req: Configuration): Configuration {
  if (!req || typeof req !== 'object' || Array.isArray(req)) return req;
  const out: Configuration = { ...req };
  if ('ifHead' in out) out.ifHead = evOptU64(out.ifHead, 'ifHead');
  if (Array.isArray(out.passages)) {
    out.passages = out.passages.map((p, i) => {
      if (!p || typeof p !== 'object' || Array.isArray(p)) return p;
      const obj = { ...(p as Configuration) };
      if ('start' in obj) obj.start = evU64(obj.start, `passages[${i}].start`);
      if ('end' in obj) obj.end = evU64(obj.end, `passages[${i}].end`);
      return obj;
    });
  }
  if (Array.isArray(out.references)) {
    out.references = out.references.map((r, i) => {
      if (!r || typeof r !== 'object' || !('storedFact' in r)) return r;
      const obj = r as Configuration;
      return {
        ...obj,
        storedFact: validateStoredFact(obj.storedFact, `references[${i}].storedFact`),
      };
    });
  }
  return out;
}
function validateReviewRequest(req: Configuration): Configuration {
  if (!req || typeof req !== 'object' || Array.isArray(req)) return req;
  const out: Configuration = { ...req };
  if ('ifHead' in out) out.ifHead = evU64(out.ifHead, 'ifHead');
  if ('policyVersion' in out) out.policyVersion = evU32(out.policyVersion, 'policyVersion');
  return out;
}
function validateWithdrawRequest(req: Configuration): Configuration {
  if (!req || typeof req !== 'object' || Array.isArray(req)) return req;
  const out: Configuration = { ...req };
  if ('ifHead' in out) out.ifHead = evOptU64(out.ifHead, 'ifHead');
  return out;
}

function decodeAdmin(v: any, key: string, countKeys: Set<string>): any {
  if (
    ['definition', 'config', 'variables', 'data', 'default', 'settings', 'bindings'].includes(key)
  )
    return v;
  // A job's payload is the application's own JSON. An evidence payload is typed metadata.
  if (key === 'payload' && countKeys === counts) return v;
  if (typeof v === 'string' && /^\d+$/.test(v)) {
    if (countKeys.has(key)) return BigInt(v);
    if (numbers.has(key)) return Number(v);
  }
  if (Array.isArray(v) && key === 'reconstructable') return v.map((pair) => pair.map(BigInt));
  if (Array.isArray(v)) return v.map((item) => decodeAdmin(item, key, countKeys));
  if (v && typeof v === 'object') {
    const out: Record<string, unknown> = {};
    for (const [k, value] of Object.entries(v)) out[k] = decodeAdmin(value, k, countKeys);
    return out;
  }
  return v;
}
export function adminResult(v: any, key = ''): any {
  return decodeAdmin(v, key, counts);
}
export function evidenceResult(v: any, key = ''): any {
  return decodeAdmin(v, key, evidenceCounts);
}

/** RDF terms in N-Triples syntax, with null for an unbound column. */
export interface ViewRow {
  terms: (string | null)[];
  count: number;
  position?: number | null;
}
export type LiveEvent =
  | {
      event: 'snapshot' | 'reset';
      commit: bigint;
      vars: string[];
      rows: ViewRow[];
      value: boolean | null;
    }
  | { event: 'diff'; commit: bigint; from: bigint; added: ViewRow[]; removed: ViewRow[] }
  | { event: 'diff'; commit: bigint; from: bigint; value: boolean }
  | { event: 'error'; code: string; message: string };
