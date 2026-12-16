import { describe, expect, it, vi } from 'vitest';
import { ApiError, type JustificationReport, type justify as justifyFn } from './api';
import {
  JustificationPanelState,
  type JustificationPanelProps,
} from './justification-panel.svelte';
import { buildClassJustificationInputs } from './reasoning-ux';

function makeReport(classIri: string): JustificationReport {
  return {
    justificationFormat: 1,
    commit: 7,
    checks: 3,
    complete: true,
    results: [
      {
        class: classIri,
        finding: null,
        holds: true,
        complete: true,
        justifications: [
          {
            facts: [
              {
                triple: [
                  { type: 'uri', value: classIri },
                  { type: 'uri', value: 'http://www.w3.org/2000/01/rdf-schema#subClassOf' },
                  { type: 'uri', value: 'http://www.w3.org/2002/07/owl#Nothing' },
                ],
                graph: 'default',
                role: 'schema',
              },
            ],
          },
        ],
      },
    ],
  };
}

describe('JustificationPanelState (P1-1 autoStart loop & P1-2 scope/errors)', () => {
  it('triggers at most one autoStart request per target and never re-triggers when synced again or after results mutate', async () => {
    const calls: Array<{ ds: string; target: unknown; opts: unknown }> = [];
    const mockJustify = vi.fn<typeof justifyFn>(async (ds, target, opts) => {
      calls.push({ ds, target, opts });
      const iri = 'class' in target && target.class ? target.class : 'http://example.org/Unknown';
      return makeReport(iri);
    });

    const panel = new JustificationPanelState(mockJustify);
    const baseProps: JustificationPanelProps = {
      ds: 'uni',
      commit: 7,
      classIri: 'http://example.org/BadA',
      profile: 'owl-rl',
      inputs: buildClassJustificationInputs('http://example.org/ont', true),
      autoStart: true,
    };

    try {
      panel.sync(baseProps);
      // Let the async justify() promise resolve and mutate `panel.results` / `panel.busy`
      await Promise.resolve();
      await Promise.resolve();

      expect(mockJustify).toHaveBeenCalledTimes(1);
      expect(panel.results).toHaveLength(1);
      expect(panel.busy).toBe(false);
      expect(panel.complete).toBe(true);
      expect(calls[0].opts).toMatchObject({
        at: '7',
        profile: 'owl-rl',
        inputs: { dataGraphs: ['http://example.org/ont'], imports: 'dataset' },
      });

      // Re-syncing the same target (including a fresh empty initials array) must NOT re-POST or wipe results.
      panel.sync({ ...baseProps, initials: [] });
      await Promise.resolve();
      expect(mockJustify).toHaveBeenCalledTimes(1);
      expect(panel.results).toHaveLength(1);

      // Switching to a different class triggers exactly one new justification POST.
      panel.sync({ ...baseProps, classIri: 'http://example.org/BadB' });
      await Promise.resolve();
      await Promise.resolve();
      expect(mockJustify).toHaveBeenCalledTimes(2);
      expect(panel.results).toHaveLength(1);
      expect(calls[1].target).toEqual({ class: 'http://example.org/BadB' });

      // Changing the ontology input graph scope triggers one new justification POST with updated inputs.
      panel.sync({
        ...baseProps,
        classIri: 'http://example.org/BadB',
        inputs: buildClassJustificationInputs('http://example.org/other', false),
      });
      await Promise.resolve();
      await Promise.resolve();
      expect(mockJustify).toHaveBeenCalledTimes(3);
      expect(calls[2].opts).toMatchObject({
        inputs: { dataGraphs: ['http://example.org/other'], imports: 'none' },
      });
    } finally {
      panel.destroy();
    }
  });

  it('surfaces a clear inline message on 4xx "no recorded materialization" errors', async () => {
    const mockJustify = vi.fn<typeof justifyFn>(async () => {
      throw new ApiError(
        400,
        'entailment analysis needs an explicit program or a recorded materialization',
      );
    });

    const panel = new JustificationPanelState(mockJustify);
    panel.sync({
      ds: 'uni',
      commit: 4,
      classIri: 'http://example.org/BadA',
      autoStart: true,
    });

    await Promise.resolve();
    await Promise.resolve();

    expect(mockJustify).toHaveBeenCalledTimes(1);
    expect(panel.busy).toBe(false);
    expect(panel.error).toContain('recorded materialization');
    expect(panel.error).toContain('OWL 2 RL');
    panel.destroy();
  });
});

it('rejects support from a different revision or class', async () => {
  const panel = new JustificationPanelState(async () => makeReport('urn:other'));
  for (const [commit, classIri] of [
    [6, 'urn:other'],
    [7, 'urn:expected'],
  ] as const) {
    panel.sync({ ds: 'uni', commit, classIri });
    await panel.justify();
    expect(panel.results).toEqual([]);
    expect(panel.error).toMatch(/revision or class/);
  }
  panel.destroy();
});
