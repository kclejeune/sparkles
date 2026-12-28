// Read-only kept classification pages and the deliberate one-request frame action.
import { ApiError, request } from './api';
import {
  formatTimeoutSeconds,
  type AxiomItem,
  type Classification,
  type ClassificationExpansion,
  type ClassifyOptions,
  type Selection,
} from './ontology';

export type { ClassificationExpansion, ClassifyOptions };

export const CLASSIFICATION_PAGE_SIZE = 100;
export const CLASSIFICATION_DISPLAY_CAP = 1000;
export type ClassificationFramePart = 'parents' | 'equivalents' | 'sources' | 'excluded';
export type ClassificationPart =
  | ClassificationFramePart
  | 'roots'
  | 'children'
  | `${'object' | 'data'}${'Roots' | 'Parents' | 'Children' | 'Equivalents'}`
  | 'typeRoots'
  | 'types'
  | 'members';
export type KeptEntityKind = 'Class' | 'ObjectProperty' | 'DataProperty' | 'NamedIndividual';
export type JustificationAvailability = 'unavailable' | 'available' | 'partial';
export type ClassificationName = {
  iri: string;
  label: string | null;
  labelLang: string | null;
  equivalenceCount?: number;
  children?: number;
  parents?: number;
  /** Optional server hint when the same relation is also stated in the asserted graph. */
  asserted?: boolean;
  /** Optional server hint when an axiom-level justification can be requested for this row. */
  explanationAvailable?: boolean;
  /** Optional server identifier for requesting a justification for this row. */
  justificationId?: string | null;
};
export type ClassificationSourceRow =
  | { kind: 'requestedGraph'; ordinal: number; graph: string }
  | { kind: 'resolvedGraph'; ordinal: number; graph: string; requested: boolean }
  | { kind: 'import'; ordinal: number; iri: string; location: string | null; graph: string | null }
  | { kind: 'warning'; ordinal: number; message: string };
export type ClassificationExcluded = AxiomItem & {
  gap:
    | { kind: 'omitted'; rule: string; message: string }
    | { kind: 'partiallyUsed'; reason: string };
};
export type ClassificationRow =
  | ClassificationName
  | ClassificationSourceRow
  | ClassificationExcluded;
export type ClassificationResult = {
  resultId: string;
  classifiedCommit: number;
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
  justifications: JustificationAvailability;
};
export type KeptCapabilities = {
  namedClasses: boolean;
  objectProperties: boolean;
  dataProperties: boolean;
  namedIndividuals: boolean;
  justifications: JustificationAvailability;
};
export type ClassificationOutcome = {
  tier: 'el' | 'horn' | 'disjunctive';
  partial: boolean;
  complete: boolean;
  consistency: 'consistent' | 'inconsistent' | 'unknown';
  excludedCount: number;
  incompleteCount: number;
  unmappedCount: number;
};
export type ClassificationPage = {
  part: ClassificationPart;
  about: string | null;
  offset: number;
  limit: number;
  total: number;
  items: ClassificationRow[];
  nextOffset: number | null;
};
export type KeptClassification = {
  justification?: string[];
  commit: number;
  status: 'available' | 'running' | 'mismatch' | 'unavailable';
  reason: string | null;
  result: ClassificationResult | null;
  outcome: ClassificationOutcome | null;
  entity: {
    iri: string;
    present: boolean;
    unsatisfiable: boolean | null;
    incomplete: boolean | null;
    representative?: string | null;
    equivalenceCount?: number | null;
    children?: number | null;
    parents?: number | null;
  } | null;
  activity: { kind: string; commit: number } | null;
  page: ClassificationPage | null;
  staleCommit: number | null;
};
export type ClassificationScope = {
  target: string;
  selection: Selection;
  commit: number;
  mode: 'lenient' | 'strict';
  languages: string[];
};
export type ClassificationView = ClassificationScope & { iri: string };
export type KeptSelection = Omit<KeptClassification, 'page'>;
export type KeptEntity = KeptSelection & {
  source: 'keptClassification';
  covers: string[];
  parents: ClassificationPage | null;
  children: ClassificationPage | null;
  equivalents: ClassificationPage | null;
  /** Optional kept individual types page when the server publishes assertion-inclusive entailments. */
  types?: ClassificationPage | null;
  /** Optional kept property/individual axioms when published by the server. */
  axioms?: AxiomItem[] | null;
};
export type KeptAxioms = KeptSelection & {
  source: 'keptClassification';
  axioms: AxiomItem[] | null;
  offset: number;
  limit: number;
  total: number | null;
  next: number | null;
};
export type ProjectedClassification = {
  commit: number;
  frame: {
    iri: string;
    result: ClassificationResult;
    outcome: ClassificationOutcome;
    unsatisfiable: boolean;
    incomplete: boolean;
    parents: { items: ClassificationName[]; total: number; truncated: boolean; limit: number };
    equivalents: { items: ClassificationName[]; total: number; truncated: boolean; limit: number };
    sources: { items: ClassificationSourceRow[]; total: number; truncated: boolean };
    excluded: { items: ClassificationExcluded[]; total: number; truncated: boolean; limit: number };
    retention: { kept: boolean; resultId: string | null };
  };
};
function scope(view: ClassificationScope) {
  return new URLSearchParams({
    graph: view.selection.graph ?? 'default',
    imports: String(view.selection.imports),
    mode: view.mode,
    at: `commit:${view.commit}`,
    lang: view.languages.join(','),
  });
}
export async function readKeptClassification(
  view: ClassificationScope & { iri?: string },
  query: {
    part?: ClassificationPart | 'status';
    assertions?: boolean;
    justify?: string;
    offset?: number;
    resultId?: string;
    about?: string;
    limit?: number;
  } = {},
  signal?: AbortSignal,
): Promise<KeptClassification> {
  const params = scope(view);
  params.set('part', query.part ?? 'status');
  if (query.assertions) params.set('assertions', 'true');
  if (query.justify) params.set('justify', query.justify);
  const about = query.about ?? view.iri;
  if (
    about &&
    query.part !== 'sources' &&
    query.part !== 'excluded' &&
    query.part !== 'roots' &&
    !query.part?.endsWith('Roots')
  )
    params.set('about', about);
  params.set('limit', String(query.limit ?? CLASSIFICATION_PAGE_SIZE));
  if (query.resultId) params.set('resultId', query.resultId);
  if (query.offset != null) params.set('offset', String(query.offset));
  const res = await request(
    `/api/v1/datasets/${encodeURIComponent(view.target)}/ontology/classification?${params}`,
    {
      headers: { Accept: 'application/json' },
      cache: 'no-store',
      signal,
    },
  );
  return await res.json();
}
/** The entity route requires an asserted named class. A taxonomy may also have built-in nodes. */
export async function readKeptEntity(
  view: ClassificationView,
  resultId: string | undefined,
  signal: AbortSignal,
): Promise<KeptEntity | null> {
  const params = scope(view);
  params.set('classification', 'kept');
  params.set('iri', view.iri);
  params.set('kind', 'Class');
  params.set('limit', String(CLASSIFICATION_PAGE_SIZE));
  if (resultId) params.set('resultId', resultId);
  try {
    const res = await request(
      `/api/v1/datasets/${encodeURIComponent(view.target)}/ontology/entity?${params}`,
      {
        headers: { Accept: 'application/json' },
        cache: 'no-store',
        signal,
      },
    );
    const { commit, iri, classification } = (await res.json()) as {
      commit: number;
      iri: string;
      classification: KeptEntity;
    };
    if (
      commit !== view.commit ||
      iri !== view.iri ||
      classification?.source !== 'keptClassification' ||
      !classification.covers.includes('namedClass')
    )
      throw new Error('The kept entity read changed the displayed source or entity.');
    return classification;
  } catch (error) {
    if (error instanceof ApiError && error.status === 404) return null;
    throw error;
  }
}

export async function readKeptAxioms(
  view: ClassificationView,
  resultId: string,
  offset: number,
  signal: AbortSignal,
): Promise<KeptAxioms> {
  const params = scope(view);
  params.delete('lang');
  params.set('classification', 'kept');
  params.set('about', view.iri);
  params.set('limit', String(CLASSIFICATION_PAGE_SIZE));
  params.set('offset', String(offset));
  params.set('resultId', resultId);
  const res = await request(
    `/api/v1/datasets/${encodeURIComponent(view.target)}/ontology/axioms?${params}`,
    {
      headers: { Accept: 'application/json' },
      cache: 'no-store',
      signal,
    },
  );
  const reply: KeptAxioms = await res.json();
  if (reply.source !== 'keptClassification')
    throw new Error('The axiom listing did not return a kept classification source.');
  return reply;
}

export function validateKeptSelection(
  reply: KeptSelection,
  view: ClassificationScope,
  opts: { assertions?: boolean } = {},
) {
  if (reply.commit !== view.commit) throw new Error('The kept read changed the displayed commit.');
  if (reply.status !== 'available') return;
  const { result, outcome } = reply;
  const expectAssertions = opts.assertions ?? false;
  if (
    !result ||
    !outcome ||
    result.classifiedCommit !== view.commit ||
    result.mode !== view.mode ||
    result.imports !== (view.selection.imports ? 'dataset' : 'none') ||
    result.assertions !== expectAssertions ||
    result.elOnly
  )
    throw new Error('The kept result has no matching source and outcome.');
}

/** Summarise which entity scopes and justification modes a kept classification advertises. */
export function keptCapabilitiesOf(
  result: ClassificationResult | null | undefined,
): KeptCapabilities {
  const caps = result?.capabilities ?? [];
  const hasPrefix = (prefix: string) => caps.some((c) => c.startsWith(prefix));
  return {
    namedClasses: hasPrefix('namedClass'),
    objectProperties: hasPrefix('objectProperty'),
    dataProperties: hasPrefix('dataProperty'),
    namedIndividuals: hasPrefix('namedIndividual'),
    justifications: result?.justifications ?? 'unavailable',
  };
}

/** Whether a kept classification result advertises entailment reads for `kind`. */
export function keptSupportsKind(
  result: ClassificationResult | null | undefined,
  kind: KeptEntityKind,
): boolean {
  const caps = keptCapabilitiesOf(result);
  switch (kind) {
    case 'Class':
      return caps.namedClasses;
    case 'ObjectProperty':
      return caps.objectProperties;
    case 'DataProperty':
      return caps.dataProperties;
    case 'NamedIndividual':
      return caps.namedIndividuals;
  }
}

/** Plain-prose summary of what an available kept classification covers. */
export function keptCoverageSummary(reply: KeptSelection): string {
  if (reply.status !== 'available') return keptAvailability(reply);
  const caps = keptCapabilitiesOf(reply.result);
  if (!caps.objectProperties && !caps.dataProperties && !caps.namedIndividuals)
    return 'The kept classification covers named classes only.';
  const scopes: string[] = [];
  if (caps.namedClasses) scopes.push('named classes');
  if (caps.objectProperties) scopes.push('object properties');
  if (caps.dataProperties) scopes.push('data properties');
  if (caps.namedIndividuals) scopes.push('named individuals');
  if (scopes.length === 1) return `The kept classification covers ${scopes[0]} only.`;
  const head = scopes.slice(0, -1).join(', ');
  return `The kept classification covers ${head} and ${scopes.at(-1)}.`;
}

/** Human-readable availability sentence for classification justifications. */
export function justificationAvailabilityText(
  justifications: JustificationAvailability | undefined,
): string {
  if (justifications === 'available') return 'Classification justifications are available.';
  if (justifications === 'partial') return 'Classification justifications are partially available.';
  return 'Classification justifications are unavailable.';
}

export function keptAvailability(reply: KeptSelection) {
  if (reply.status === 'running') return 'Classification is running for this source.';
  if (reply.reason === 'unsupportedScope') return 'This view does not share a kept classification.';
  if (reply.staleCommit != null)
    return `The kept classification is stale. It covers commit ${reply.staleCommit}.`;
  if (reply.status === 'mismatch')
    return 'The kept classification does not match this source or result pin.';
  return 'No kept classification is available for this source.';
}

/** Only a deliberate Classify action calls this POST. Pagination always uses GET. */
export async function projectClassification(
  view: ClassificationView,
  signal?: AbortSignal,
  options?: ClassifyOptions,
): Promise<ProjectedClassification> {
  const params = new URLSearchParams({ at: `commit:${view.commit}` });
  const timeoutSec = formatTimeoutSeconds(options?.timeoutMs);
  if (timeoutSec) params.set('timeout', timeoutSec);
  const body: Record<string, unknown> = {
    graph: view.selection.graph ?? 'default',
    imports: view.selection.imports,
    mode: view.mode,
    // the kept classification is of the terminology alone
    assertions: false,
    projection: 'frame',
    about: view.iri,
    limit: CLASSIFICATION_PAGE_SIZE,
    lang: view.languages,
  };
  if (options?.partial) body.partial = true;
  if (options?.expansion) body.expansion = options.expansion;
  const res = await request(
    `/api/v1/datasets/${encodeURIComponent(view.target)}/ontology/classify?${params}`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify(body),
      signal,
    },
  );
  return await res.json();
}

type ClauseSource = Pick<
  ClassificationResult,
  | 'resultId'
  | 'inputFingerprint'
  | 'contentFingerprint'
  | 'familyId'
  | 'boundStoreId'
  | 'assertions'
> & { sourceFingerprint?: string };
export type KeptClause = {
  view: ClassificationScope;
  source: ClauseSource;
  part: ClassificationPart | 'status';
  about: string;
  iri: string;
  offset?: number;
};

/** Explicit comparison pages have the publication ID but no kept-page offset.
 * Locate the clause only within that publication when the drawer opens. */
export function comparisonProof(
  target: string,
  selection: Selection,
  commit: number | undefined,
  classification: Classification | null | undefined,
) {
  const identity = classification?.classificationSource;
  const resultId = classification?.resultId;
  if (
    !identity?.inputFingerprint ||
    !resultId ||
    classification?.partial ||
    !classification?.consistent ||
    classification.commit !== commit ||
    identity.commit !== commit ||
    !Number.isSafeInteger(commit)
  )
    return null;
  const view: ClassificationScope = {
    target,
    selection: { ...selection },
    mode: 'lenient',
    commit: identity.commit,
    languages: [],
  };
  const source = {
    ...identity,
    inputFingerprint: identity.inputFingerprint,
    resultId,
    assertions: false,
  };
  return (
    opener: HTMLElement,
    about: string,
    part: 'parents' | 'equivalents' | 'status' = 'status',
    iri = 'http://www.w3.org/2002/07/owl#Nothing',
  ) => ({
    kind: 'ontology' as const,
    opener,
    clause: { view, source, part, about, iri },
  });
}

export function supportError(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 408 || error.code === 'timeout')
      return 'The server ran out of time while checking the justification. ' + error.message;
    if (error.budget?.kind === 'memory')
      return `The justification needs ${error.budget.requested} bytes. The server allows ${error.budget.limit} bytes.`;
    if (error.message.includes('byte budget'))
      return 'The server refused the justification. ' + error.message;
  }
  return error instanceof Error ? error.message : 'No verified support is available.';
}

export async function explainKeptClause(clause: KeptClause, signal: AbortSignal) {
  const { view, source, part, about, iri } = clause;
  const changed = () => new Error('The selected clause or its reasoning source changed.');
  if (
    !source.resultId ||
    !source.inputFingerprint ||
    !source.contentFingerprint ||
    !source.boundStoreId ||
    !source.familyId ||
    !Number.isSafeInteger(view.commit)
  )
    throw changed();
  const verify = (answer: KeptClassification) => {
    validateKeptSelection(answer, view, source);
    const result = answer.result;
    if (
      answer.status !== 'available' ||
      !result ||
      result.resultId !== source.resultId ||
      result.inputFingerprint !== source.inputFingerprint ||
      result.familyId !== source.familyId ||
      (source.sourceFingerprint != null && result.sourceFingerprint !== source.sourceFingerprint) ||
      result.contentFingerprint !== source.contentFingerprint ||
      result.boundStoreId !== source.boundStoreId
    )
      throw changed();
  };
  const pin = {
    part,
    about,
    assertions: source.assertions,
    resultId: source.resultId,
  };
  let offset = clause.offset ?? 0;
  if (clause.offset == null && part !== 'status') {
    for (;;) {
      const answer = await readKeptClassification(view, { ...pin, offset }, signal);
      verify(answer);
      const page = answer.page;
      if (
        page?.part !== part ||
        page.about !== about ||
        page.offset !== offset ||
        page.items.length > CLASSIFICATION_PAGE_SIZE
      )
        throw changed();
      const index = page.items.findIndex((row) => 'iri' in row && row.iri === iri);
      if (index >= 0) {
        offset += index;
        break;
      }
      if (
        !page.items.length ||
        page.nextOffset !== offset + page.items.length ||
        page.nextOffset >= CLASSIFICATION_DISPLAY_CAP
      )
        throw changed();
      offset = page.nextOffset;
    }
  }
  const answer = await readKeptClassification(
    view,
    { ...pin, offset, limit: 1, justify: iri },
    signal,
  );
  verify(answer);
  const { page, justification } = answer;
  if (
    (part === 'status'
      ? answer.entity?.iri !== about ||
        !answer.entity.unsatisfiable ||
        iri !== 'http://www.w3.org/2002/07/owl#Nothing'
      : page?.part !== part ||
        page.about !== about ||
        page.offset !== offset ||
        page.items.length !== 1 ||
        (page.items[0] as ClassificationName).iri !== iri) ||
    !Array.isArray(justification) ||
    justification.some((a) => typeof a !== 'string')
  )
    throw changed();
  return justification;
}
