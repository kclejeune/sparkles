import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import ClassificationFrameView from './components/ClassificationFrame.svelte';
import {
  justificationAvailabilityText,
  keptCapabilitiesOf,
  keptCoverageSummary,
  keptSupportsKind,
  type ClassificationOutcome,
  type ClassificationResult,
  type KeptClassification,
} from './classification-read';

const baseResult: ClassificationResult = {
  resultId: 'res-1',
  classifiedCommit: 7,
  boundStoreId: 'branch-a',
  familyId: 'family-a',
  inputFingerprint: 'in-fp',
  sourceFingerprint: 'src-fp',
  contentFingerprint: 'cnt-fp',
  imports: 'dataset',
  mode: 'lenient',
  assertions: false,
  elOnly: false,
  partialRequested: true,
  expansion: 'eager',
  sourceCounts: { requestedGraphs: 1, resolvedGraphs: 1, imports: 0, warnings: 0 },
  capabilities: ['namedClassDirectParents'],
  justifications: 'unavailable',
};

const emptyPage = () => ({
  items: [] as unknown[],
  total: 0,
  next: null as number | null,
  loaded: true,
  loading: false,
  error: null as string | null,
  failedOffset: null as number | null,
});

const fixture = vi.hoisted(() => ({
  reply: null as KeptClassification | null,
  parts: {
    parents: {
      items: [] as unknown[],
      total: 0,
      next: null as number | null,
      loaded: true,
      loading: false,
      error: null as string | null,
      failedOffset: null as number | null,
    },
    equivalents: {
      items: [] as unknown[],
      total: 0,
      next: null as number | null,
      loaded: true,
      loading: false,
      error: null as string | null,
      failedOffset: null as number | null,
    },
    sources: {
      items: [] as unknown[],
      total: 0,
      next: null as number | null,
      loaded: true,
      loading: false,
      error: null as string | null,
      failedOffset: null as number | null,
    },
    axioms: {
      items: [] as unknown[],
      total: 0,
      next: null as number | null,
      loaded: false,
      loading: false,
      error: null as string | null,
      failedOffset: null as number | null,
    },
    excluded: {
      items: [] as unknown[],
      total: 0,
      next: null as number | null,
      loaded: true,
      loading: false,
      error: null as string | null,
      failedOffset: null as number | null,
    },
  },
  isolated: false,
  error: null as string | null,
}));

vi.mock('./classification-frame.svelte', () => ({
  ClassificationFrame: class {
    reply = fixture.reply;
    parts = fixture.parts;
    loading = false;
    computing = false;
    error = fixture.error;
    isolated = fixture.isolated;
    reset() {}
    drop() {}
    refresh() {}
    classify() {}
    more() {}
  },
}));

const renderFrame = (classifyOptions?: {
  partial?: boolean;
  timeoutMs?: number;
  expansion?: 'cautious' | 'eager';
}) =>
  render(ClassificationFrameView, {
    props: {
      target: 'uni',
      graph: null,
      iri: 'urn:OpenClass',
      commit: 7,
      items: [],
      classifyOptions,
    },
  }).body;

function availableReply(
  outcome: ClassificationOutcome,
  entity: NonNullable<KeptClassification['entity']>,
): KeptClassification {
  return {
    commit: 7,
    status: 'available',
    reason: null,
    result: baseResult,
    outcome,
    entity,
    activity: null,
    page: null,
    staleCommit: null,
  };
}

beforeEach(() => {
  fixture.reply = null;
  fixture.parts = {
    parents: emptyPage(),
    equivalents: emptyPage(),
    sources: emptyPage(),
    excluded: emptyPage(),
    axioms: emptyPage(),
  };
  fixture.isolated = false;
  fixture.error = null;
});

describe('ClassificationFrame partial classification rendering', () => {
  it('renders deadline, partial and expansion controls initialized from classifyOptions when no kept classification is available', () => {
    fixture.reply = {
      commit: 7,
      status: 'unavailable',
      reason: 'notKept',
      result: null,
      outcome: null,
      entity: null,
      activity: null,
      page: null,
      staleCommit: null,
    };
    const body = renderFrame({ partial: true, timeoutMs: 2500, expansion: 'eager' });
    expect(body).toContain('Allow partial');
    expect(body).toContain('checked');
    expect(body).toContain('Deadline (s)');
    expect(body).toContain('placeholder="Server default"');
    expect(body).toContain('value="2.5"');
    expect(body).toContain('Expansion');
    expect(body).toContain('Cautious');
    expect(body).toContain('Eager');
    expect(body).toContain('Classify');
  });

  it('preserves sub-millisecond classifyOptions deadlines on initial render without disabling Classify', () => {
    fixture.reply = {
      commit: 7,
      status: 'unavailable',
      reason: 'notKept',
      result: null,
      outcome: null,
      entity: null,
      activity: null,
      page: null,
      staleCommit: null,
    };
    const body = renderFrame({ timeoutMs: 0.4 });
    expect(body).toContain('value="0.0004"');
    expect(body).not.toContain('Deadline must be greater than zero.');
  });

  it('keeps the classify form visible after a POST error so users can adjust options and retry', () => {
    fixture.reply = null;
    fixture.error = 'classification timed out';
    const body = renderFrame({ timeoutMs: 500 });
    expect(body).toContain('classification timed out');
    expect(body).toContain('Allow partial');
    expect(body).toContain('Deadline (s)');
    expect(body).toContain('value="0.5"');
    expect(body).toContain('Classify');
  });

  it('shows partial hierarchy, tier, open-class marker, unknown consistency and excluded/unmapped notices without fabricated row badges', () => {
    fixture.reply = availableReply(
      {
        tier: 'disjunctive',
        partial: true,
        complete: false,
        consistency: 'unknown',
        excludedCount: 2,
        incompleteCount: 3,
        unmappedCount: 1,
      },
      { iri: 'urn:OpenClass', present: true, unsatisfiable: false, incomplete: true },
    );
    fixture.parts.parents = {
      ...emptyPage(),
      items: [{ iri: 'urn:OpenParent', label: 'Open Parent', labelLang: 'en' }],
      total: 1,
    };
    fixture.isolated = true;
    const body = renderFrame();
    expect(body).toContain('DISJUNCTIVE');
    expect(body).toContain('Partial · 3 open classes');
    expect(body).toContain('Consistency unknown');
    expect(body).toContain(
      'Consistency is unknown because the classification stopped before deciding it.',
    );
    expect(body).toContain('Open class');
    expect(body).toContain(
      'This class is left open in this partial classification and may miss inferred clauses.',
    );
    expect(body).toContain('Open Parent');
    expect(body).not.toContain('>Open<');
    expect(body).toContain('omitted or partly used 2');
    expect(body).toContain('triple of the input map to no axiom');
    expect(body).toContain('Classify with deadline or partial options');
  });

  it('shows a stale source and makes the materialized fallback a distinct action', () => {
    fixture.reply = {
      commit: 7,
      status: 'mismatch',
      reason: 'commitMismatch',
      staleCommit: 6,
      activity: null,
      entity: null,
      result: null,
      outcome: null,
      page: null,
    };
    const body = renderFrame();
    expect(body).toContain('The kept classification is stale. It covers commit 6.');
    expect(body).toContain('Read fresh materialized axioms');
    expect(body).not.toContain('Materialized inferred axioms');
    expect(body).not.toContain('Kept taxonomy axioms');
  });

  it('shows the exact kept axiom listing with inferred badges and a page total', () => {
    fixture.reply = availableReply(
      {
        tier: 'el',
        partial: false,
        complete: true,
        consistency: 'consistent',
        excludedCount: 0,
        incompleteCount: 0,
        unmappedCount: 0,
      },
      { iri: 'urn:OpenClass', present: true, unsatisfiable: false, incomplete: false },
    );
    fixture.parts.axioms = {
      ...emptyPage(),
      total: 1,
      items: [{ type: 'SubClassOf', ofn: 'SubClassOf(<urn:C> <urn:OpenClass>)' }],
    };
    const body = renderFrame();
    expect(body).toContain('Kept taxonomy axioms');
    expect(body).toContain('SubClassOf(&lt;urn:C> &lt;urn:OpenClass>)');
    expect(body).toContain('>Inferred<');
    expect(body).toContain('Read 1 of 1 taxonomy axioms.');
  });

  it('distinguishes consistent and inconsistent outcomes from unknown', () => {
    fixture.reply = availableReply(
      {
        tier: 'horn',
        partial: false,
        complete: true,
        consistency: 'consistent',
        excludedCount: 0,
        incompleteCount: 0,
        unmappedCount: 0,
      },
      { iri: 'urn:OpenClass', present: true, unsatisfiable: false, incomplete: false },
    );
    const consistentBody = renderFrame();
    expect(consistentBody).toContain('HORN');
    expect(consistentBody).toContain('Consistent');
    expect(consistentBody).not.toContain('Consistency unknown');
    expect(consistentBody).not.toContain('Open class');

    fixture.reply = availableReply(
      {
        tier: 'disjunctive',
        partial: false,
        complete: true,
        consistency: 'inconsistent',
        excludedCount: 0,
        incompleteCount: 0,
        unmappedCount: 0,
      },
      { iri: 'urn:OpenClass', present: true, unsatisfiable: true, incomplete: false },
    );
    const inconsistentBody = renderFrame();
    expect(inconsistentBody).toContain('Inconsistent');
    expect(inconsistentBody).toContain('The ontology is inconsistent.');
    expect(inconsistentBody).not.toContain('Consistency unknown');
  });

  it('hides unsatisfiability justification controls when justifications are unavailable', () => {
    fixture.reply = availableReply(
      {
        tier: 'el',
        partial: false,
        complete: true,
        consistency: 'consistent',
        excludedCount: 0,
        incompleteCount: 0,
        unmappedCount: 0,
      },
      { iri: 'urn:OpenClass', present: true, unsatisfiable: true, incomplete: false },
    );
    const body = renderFrame();
    expect(body).toContain('This class is unsatisfiable.');
    expect(body).not.toContain('Explain unsatisfiability');
    expect(body).toContain('Classification justifications are unavailable.');
  });

  it('keeps unbound unsatisfiability probes suppressed even when justifications are advertised, while reporting availability and badges', () => {
    fixture.reply = {
      ...availableReply(
        {
          tier: 'el',
          partial: false,
          complete: true,
          consistency: 'consistent',
          excludedCount: 0,
          incompleteCount: 0,
          unmappedCount: 0,
        },
        { iri: 'urn:OpenClass', present: true, unsatisfiable: true, incomplete: false },
      ),
      result: { ...baseResult, justifications: 'available' },
    };
    fixture.parts.parents = {
      ...emptyPage(),
      items: [
        { iri: 'urn:ParentA', label: 'Parent A', labelLang: 'en', asserted: true },
        { iri: 'urn:ParentB', label: 'Parent B', labelLang: 'en' },
      ],
      total: 2,
    };
    const body = renderFrame();
    expect(body).toContain('This class is unsatisfiable.');
    expect(body).not.toContain('Explain unsatisfiability');
    expect(body).toContain('Classification justifications are available.');
    expect(body).toContain('>Inferred<');
    expect(body).toContain('>Asserted<');
  });
});

describe('kept classification capability and coverage helpers', () => {
  it('preserves named-classes-only summary when only class capabilities are advertised', () => {
    const reply = availableReply(
      {
        tier: 'el',
        partial: false,
        complete: true,
        consistency: 'consistent',
        excludedCount: 0,
        incompleteCount: 0,
        unmappedCount: 0,
      },
      { iri: 'urn:C', present: true, unsatisfiable: false, incomplete: false },
    );
    expect(keptCoverageSummary(reply)).toBe('The kept classification covers named classes only.');
    expect(keptSupportsKind(reply.result, 'Class')).toBe(true);
    expect(keptSupportsKind(reply.result, 'ObjectProperty')).toBe(false);
    expect(keptSupportsKind(reply.result, 'DataProperty')).toBe(false);
    expect(keptSupportsKind(reply.result, 'NamedIndividual')).toBe(false);
  });

  it('adapts coverage summary and kind support when property and individual capabilities are returned', () => {
    const extended: ClassificationResult = {
      ...baseResult,
      capabilities: [
        'namedClassDirectParents',
        'objectPropertyRoots',
        'dataPropertyDirectParents',
        'namedIndividualTypes',
      ],
      justifications: 'partial',
    };
    const caps = keptCapabilitiesOf(extended);
    expect(caps).toEqual({
      namedClasses: true,
      objectProperties: true,
      dataProperties: true,
      namedIndividuals: true,
      justifications: 'partial',
    });
    expect(keptSupportsKind(extended, 'ObjectProperty')).toBe(true);
    expect(keptSupportsKind(extended, 'DataProperty')).toBe(true);
    expect(keptSupportsKind(extended, 'NamedIndividual')).toBe(true);
    const reply = {
      ...availableReply(
        {
          tier: 'el',
          partial: false,
          complete: true,
          consistency: 'consistent',
          excludedCount: 0,
          incompleteCount: 0,
          unmappedCount: 0,
        },
        { iri: 'urn:C', present: true, unsatisfiable: false, incomplete: false },
      ),
      result: extended,
    };
    expect(keptCoverageSummary(reply)).toBe(
      'The kept classification covers named classes, object properties, data properties and named individuals.',
    );
    expect(justificationAvailabilityText('unavailable')).toBe(
      'Classification justifications are unavailable.',
    );
    expect(justificationAvailabilityText('partial')).toBe(
      'Classification justifications are partially available.',
    );
    expect(justificationAvailabilityText('available')).toBe(
      'Classification justifications are available.',
    );
  });
});
