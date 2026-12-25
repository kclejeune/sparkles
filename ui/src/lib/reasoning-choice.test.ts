import { describe, expect, it } from 'vitest';
import {
  isProfileChoice,
  isReasoningChoice,
  profileOf,
  reasoningBadge,
  reasoningOf,
} from './reasoning-choice';

describe('reasoning choices', () => {
  it('sends nothing for the default and false for Off', () => {
    expect(reasoningOf('')).toBeUndefined();
    expect(reasoningOf('false')).toBe(false);
    expect(reasoningOf('auto')).toBe('auto');
  });

  it('names a profile only with a mode that derives at query time', () => {
    expect(profileOf('demand', 'rdfs')).toBe('rdfs');
    expect(profileOf('auto', '')).toBeUndefined();
    expect(profileOf('materialized', 'rdfs')).toBeUndefined();
    expect(profileOf(false, 'rdfs')).toBeUndefined();
    expect(profileOf(undefined, 'rdfs')).toBeUndefined();
  });

  it('accepts only known choices', () => {
    expect(isReasoningChoice('demand')).toBe(true);
    expect(isReasoningChoice(false)).toBe(false);
    expect(isReasoningChoice(undefined)).toBe(false);
    expect(isProfileChoice('owl-ql')).toBe(true);
    expect(isProfileChoice('owl-dl')).toBe(false);
  });

  it('labels what a read asked for, and nothing for the default', () => {
    expect(reasoningBadge(undefined)).toBeNull();
    expect(reasoningBadge(null, 'rdfs')).toBeNull();
    expect(reasoningBadge(false)?.text).toBe('No inferences');
    expect(reasoningBadge(true)?.text).toBe('Materialized');
    expect(reasoningBadge('auto')?.text).toBe('Auto');
    expect(reasoningBadge('demand', 'owl-rl')?.text).toBe('Demand · OWL 2 RL');
    expect(reasoningBadge('materialized', 'owl-rl')?.text).toBe('Materialized');
  });
});
