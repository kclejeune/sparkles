import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import MaterializedFrameView from './components/MaterializedFrame.svelte';
import type { TermPage } from './browse';
import type { MaterializationSource } from './inferred-read';

const OWL = 'http://www.w3.org/2002/07/owl#';
const INFERRED = 'urn:x-sparkles:inferred';

const source: MaterializationSource = {
  kind: 'materialization',
  sourceId: `sha256:${'a'.repeat(64)}`,
  profile: 'owl-rl',
  producerCommit: 7,
  commit: 7,
  boundStoreId: 'branch-a',
  familyId: 'family-a',
  inputGraphs: ['default'],
  inputGraphCount: 1,
  inputGraphsTruncated: false,
  warnings: [],
  warningCount: 0,
  warningsTruncated: false,
  complete: null,
  consistency: 'unknown',
  justifications: 'unavailable',
};

const fixture = vi.hoisted(() => ({
  page: null as Partial<TermPage> | null,
  loading: false,
  error: null as string | null,
}));

vi.mock('./materialized-frame.svelte', () => ({
  MaterializedFrame: class {
    page = fixture.page;
    loading = fixture.loading;
    error = fixture.error;
    reset() {}
    drop() {}
    refresh() {}
  },
}));

beforeEach(() => {
  fixture.page = null;
  fixture.loading = false;
  fixture.error = null;
});

describe('MaterializedFrame rendering', () => {
  it('renders asserted vs inferred badges, summary counts and filter toggle while suppressing Explain by default', () => {
    fixture.page = {
      iri: 'urn:ada',
      commit: 7,
      inferenceSource: source,
      axioms: [
        {
          type: 'ClassAssertion',
          ofn: 'ClassAssertion(<urn:Artist> <urn:ada>)',
          axiom: { type: 'ClassAssertion', class: 'urn:Artist', individual: 'urn:ada' },
          graph: INFERRED,
        },
        {
          type: 'ClassAssertion',
          ofn: 'ClassAssertion(<urn:Musician> <urn:ada>)',
          axiom: { type: 'ClassAssertion', class: 'urn:Musician', individual: 'urn:ada' },
          graph: INFERRED,
        },
        {
          type: 'ClassAssertion',
          ofn: `ClassAssertion(<${OWL}Thing> <urn:ada>)`,
          axiom: { type: 'ClassAssertion', class: OWL + 'Thing', individual: 'urn:ada' },
          graph: INFERRED,
        },
      ],
      names: {
        'urn:Artist': {
          label: 'Artist',
          labelLang: 'en',
          shortForm: null,
          kinds: ['class'],
          deprecated: false,
        },
        'urn:Musician': {
          label: 'Musician',
          labelLang: 'en',
          shortForm: null,
          kinds: ['class'],
          deprecated: false,
        },
      },
      statements: [],
      statementsTruncated: false,
      warnings: [],
    };
    const body = render(MaterializedFrameView, {
      props: {
        target: 'uni',
        graph: null,
        kind: 'NamedIndividual',
        iri: 'urn:ada',
        commit: 7,
        items: [
          {
            type: 'ClassAssertion',
            ofn: 'ClassAssertion(<urn:Musician> <urn:ada>)',
            axiom: { type: 'ClassAssertion', class: 'urn:Musician', individual: 'urn:ada' },
            graph: 'default',
          },
        ],
      },
    }).body;

    expect(body).toContain('1 inferred only · 1 also asserted');
    expect(body).toContain('Hide also asserted');
    expect(body).toContain('>Inferred<');
    expect(body).toContain('>Asserted<');
    expect(body).not.toContain('Explain derivation for');
    expect(body).toContain('One trivial entailment');
  });

  it('renders Explain for ground axioms and omits it for complex property chains when explainSupported is enabled', () => {
    fixture.page = {
      iri: 'urn:ancestorOf',
      commit: 7,
      inferenceSource: source,
      axioms: [
        {
          type: 'SubObjectPropertyOf',
          ofn: 'SubObjectPropertyOf(ObjectPropertyChain(<urn:parentOf> <urn:parentOf>) <urn:ancestorOf>)',
          axiom: {
            type: 'SubObjectPropertyOf',
            chain: ['urn:parentOf', 'urn:parentOf'],
            superProperty: 'urn:ancestorOf',
          },
          graph: INFERRED,
        },
        {
          type: 'TransitiveObjectProperty',
          ofn: 'TransitiveObjectProperty(<urn:ancestorOf>)',
          axiom: { type: 'TransitiveObjectProperty', property: 'urn:ancestorOf' },
          graph: INFERRED,
        },
      ],
      names: {
        'urn:parentOf': {
          label: 'parentOf',
          labelLang: 'en',
          shortForm: null,
          kinds: ['objectProperty'],
          deprecated: false,
        },
      },
      statements: [],
      statementsTruncated: false,
      warnings: [],
    };
    const body = render(MaterializedFrameView, {
      props: {
        target: 'uni',
        graph: null,
        kind: 'ObjectProperty',
        iri: 'urn:ancestorOf',
        commit: 7,
        explainSupported: true,
        items: [],
      },
    }).body;

    expect(body).toContain('SubPropertyChain:');
    expect(body).toContain('Characteristics:');
    expect(body).toContain('Explain derivation for TransitiveObjectProperty(&lt;urn:ancestorOf>)');
    expect(body).not.toContain('Explain derivation for SubObjectPropertyOf(ObjectPropertyChain');
  });
});
