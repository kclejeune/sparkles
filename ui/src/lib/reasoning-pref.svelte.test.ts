import { render } from 'svelte/server';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import AskTurn from './components/ask/AskTurn.svelte';
import FacetPanel from './components/FacetPanel.svelte';
import ReasoningSelect from './components/ReasoningSelect.svelte';
import type { ThreadTurn } from './ask-thread';
import { REASONING_KEY, ReasoningPref } from './reasoning-pref.svelte';

let kept: Map<string, string>;
beforeEach(() => {
  kept = new Map();
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => kept.get(k) ?? null,
    setItem: (k: string, v: string) => void kept.set(k, v),
    removeItem: (k: string) => void kept.delete(k),
  });
});
afterEach(() => vi.unstubAllGlobals());

describe('ReasoningPref', () => {
  it('starts at the default of the dataset and sends nothing', () => {
    const p = new ReasoningPref();
    expect([p.mode, p.profile, p.queryTime]).toEqual(['', '', false]);
    expect(p.body()).toEqual({});
  });

  it('keeps the mode and profile for the next visit', () => {
    const p = new ReasoningPref();
    p.mode = 'demand';
    p.profile = 'rdfs';
    const next = new ReasoningPref();
    expect(next.body()).toEqual({ reasoning: 'demand', reasoningProfile: 'rdfs' });
    // another mode sends no profile, and demand finds its profile again
    next.mode = 'false';
    expect(next.body()).toEqual({ reasoning: false });
    next.mode = 'auto';
    expect(next.body()).toEqual({ reasoning: 'auto', reasoningProfile: 'rdfs' });
  });

  it('takes over what the Query page kept, and prefers its own', () => {
    kept.set(
      'sparkles.querySettings',
      JSON.stringify({ limit: 1000, reasoningMode: 'auto', reasoningProfile: 'owl-ql' }),
    );
    expect(new ReasoningPref().body()).toEqual({ reasoning: 'auto', reasoningProfile: 'owl-ql' });
    // the Query page drops the mode from its settings on its next save
    kept.set('sparkles.querySettings', JSON.stringify({ limit: 1000 }));
    expect(new ReasoningPref().body()).toEqual({ reasoning: 'auto', reasoningProfile: 'owl-ql' });
    kept.set(REASONING_KEY, JSON.stringify({ mode: '', profile: '' }));
    expect(new ReasoningPref().body()).toEqual({});
  });

  it('reads the older inferences box and drops values it does not know', () => {
    kept.set('sparkles.queryTabs', JSON.stringify({ inferences: false }));
    expect(new ReasoningPref().reasoning).toBe(false);
    kept.set(REASONING_KEY, JSON.stringify({ mode: 'dream', profile: 7 }));
    expect(new ReasoningPref().body()).toEqual({});
  });
});

describe('ReasoningSelect', () => {
  it('names what it applies to and offers a profile only at query time', () => {
    const pref = new ReasoningPref();
    const off = render(ReasoningSelect, { props: { what: 'Ask', pref } }).body;
    expect(off).toContain('aria-label="Reasoning for Ask"');
    expect(off).not.toContain('Rules for Ask');
    pref.mode = 'demand';
    pref.profile = 'owl-rl';
    const on = render(ReasoningSelect, { props: { what: 'Ask', pref } }).body;
    expect(on).toContain('aria-label="Rules for Ask"');
    expect(on).toMatch(/value="demand"[^>]* selected/);
    expect(on).toMatch(/value="owl-rl"[^>]* selected/);
  });
});

describe('the reasoning indicators', () => {
  const none = () => {};
  const askTurn = (over: Partial<ThreadTurn>) =>
    render(AskTurn, {
      props: {
        turn: { key: 'k', question: 'Who?', status: 'done', trail: [], ...over } as ThreadTurn,
        ds: 'org',
        prefixes: {},
        onquery: none,
        onexplore: none,
        onsave: none,
        onfeedback: none,
        onclarify: none,
        ontryharder: none,
        onsource: none,
        onrerun: async () => null,
      },
    }).body;

  it('mark an Ask turn with the mode it asked for', () => {
    expect(askTurn({ reasoning: 'demand', reasoningProfile: 'rdfs' })).toContain('Demand · RDFS');
    expect(askTurn({ reasoning: false })).toContain('No inferences');
    expect(askTurn({})).not.toContain('Reasoning: ');
  });

  it('mark the facets with the mode they count with', () => {
    const facets = (over: object) =>
      render(FacetPanel, { props: { ds: 'org', within: null, setLabel: 'people', ...over } }).body;
    expect(facets({ reasoning: 'auto', reasoningProfile: 'owl-ql' })).toContain('Auto · OWL 2 QL');
    expect(facets({})).not.toContain('Counted with reasoning');
  });
});
