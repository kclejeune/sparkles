import type { Dataset } from './index.js';
import { adminOptions } from './admin-options.js';
import { capture } from './options.js';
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
import type {
  AdminCall,
  Configuration,
  GroupsRequest,
  GroupsOptions,
  GroupsAnswer,
  MappingInputs,
  MappingRunOptions,
  MappingRun,
  Setting,
  InferencePolicy,
  CommitInfo,
  DatasetInfo,
  SnapshotInfo,
  BranchInfo,
  RelinkResult,
  MergeResult,
  GuardOutcome,
  ValidationReport,
  Change,
  ChangePage,
  HistoryStatus,
  JobFailure,
  JobLease,
  JobPublication,
  JobPublished,
  MemoryRead,
  MemoryTimeline,
  MemoryResult,
  MemoryAssertion,
  ShapeTemplateRequest,
  ViewRow,
  LiveEvent,
} from './admin/types.js';
import type {
  OntologyGraph,
  OntologySelection,
  OntologyRead,
  AxiomInput,
  OntologyAxiom,
  OntologyMaterializedRead,
  OntologyInferences,
  OntologySummary,
  OntologyAxiomQuery,
  OntologyAxiomPage,
  KeptAxiomPage,
  KeptSelector,
  OntologyEntityPage,
  OntologySearchPage,
  OntologyHierarchy,
  OntologyIndividuals,
  OntologyTerm,
  OntologyEntity,
  OntologyCheck,
  OntologyEdit,
  OntologyDiff,
  OntologyClassification,
  OntologyFrameClassification,
  KeptClassification,
  ClassificationPart,
  DlAnswer,
  ManchesterAs,
  ManchesterParsed,
  DlQueryAnswer,
} from './admin/ontology-types.js';
import type {
  EvidenceSettingsStatus,
  EvidenceHoldsPage,
  EvidenceHoldAcquired,
  EvidenceWriteOptions,
  EvidenceReadOptions,
  EvidenceProposeResult,
  EvidenceReviewResult,
  EvidenceWithdrawResult,
  EvidenceValidityResult,
  EvidenceResolveResult,
  EvidenceClaimStatesResult,
  EvidenceEntitiesResult,
  EvidenceDependentsResult,
} from './admin/evidence-types.js';
import {
  jobVersion,
  evAt,
  evU64,
  evOptU64,
  evU32,
  validateHoldCommits,
  validateResolveRequest,
  validateProposeRequest,
  validateReviewRequest,
  validateWithdrawRequest,
} from './admin/decode.js';

export * from './admin/types.js';
export * from './admin/ontology-types.js';
export * from './admin/evidence-types.js';
export { adminResult, evidenceResult } from './admin/decode.js';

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
      /** One page of the axioms (`limit` and `offset`), as `GET /api/v1/datasets/{ds}/ontology/axioms` lists them. */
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
        const {
          batch = 1000,
          timeout,
          ...rest
        } = capture(o, [...adminOptions('ontology.axioms', false), 'batch']);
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
       * tolerated, ranked as `GET /api/v1/datasets/{ds}/ontology/search` ranks them. `lang` lists the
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
