import { describe, expect, it } from 'vitest';
import type { ReasoningStatus, ReasonInputs } from './api';
import { matchProgram, namedGraphs } from './explanation-program';

const record = (over: Partial<ReasoningStatus> = {}) =>
  ({ profile: 'rdfs', inferred: 1, warnings: [], ...over }) as ReasoningStatus;
const onto: ReasonInputs = {
  dataGraphs: ['default'],
  ontologyGraphs: ['urn:onto'],
  imports: 'dataset',
};

describe('matchProgram', () => {
  it('names the recorded profile, so a query-time profile cannot replace it', () => {
    expect(matchProgram('', record(), { profile: 'owl-rl' })).toMatchObject({
      ok: true,
      profile: 'rdfs',
    });
    const m = matchProgram('', record({ inputs: onto }), {});
    expect(m.ok && [...namedGraphs(m.inputs)]).toEqual(['default', 'urn:onto']);
  });

  it('refuses input graphs that differ from the comparison', () => {
    // the comparison reads the recorded inputs, the explanation the setting's
    expect(matchProgram('', record(), { inputs: onto })).toMatchObject({
      ok: false,
      message: expect.stringContaining('other input graphs'),
    });
    // a named profile compares over the default inputs, not the recorded ones
    expect(matchProgram('owl-rl', record({ inputs: onto }), {}).ok).toBe(false);
    expect(matchProgram('owl-rl', record(), null).ok).toBe(true);
    expect(matchProgram('owl-rl', null, null).ok).toBe(true);
    const mapped = { ...onto, locationMapping: [{ name: 'urn:a', altName: 'urn:b' }] };
    expect(matchProgram('', record({ inputs: mapped }), { inputs: onto }).ok).toBe(false);
    expect(matchProgram('', record({ inputs: { ...onto, invalid: true } }), {}).ok).toBe(false);
    // the order of the graphs and the defaults left out make no difference
    expect(
      matchProgram('', record({ inputs: onto }), {
        inputs: { dataGraphs: ['urn:onto', 'default'], maxImports: 100 },
      }).ok,
    ).toBe(true);
  });

  it('refuses other rules and vocabularies', () => {
    expect(matchProgram('', null, {}).ok).toBe(false);
    // an explanation applies backward rules, which the comparison skips, whatever is set
    for (const setting of [null, {}, { profile: 'rules' }, { profile: 'rdfs' }])
      expect(matchProgram('', record({ profile: 'rules' }), setting)).toMatchObject({
        ok: false,
        message: expect.stringContaining('custom rules'),
      });
    // a named program is compared and explained without the recorded rules
    expect(matchProgram('rdfs', record({ profile: 'rules' }), {})).toMatchObject({
      ok: true,
      profile: 'rdfs',
    });
    const geo = record({ vocabularies: ['geosparql'] });
    expect(matchProgram('', geo, {}).ok).toBe(true);
    // the recorded vocabularies join an explanation of the same profile
    expect(matchProgram('rdfs', geo, {}).ok).toBe(false);
    expect(matchProgram('owl-rl', geo, {}).ok).toBe(true);
  });
});
