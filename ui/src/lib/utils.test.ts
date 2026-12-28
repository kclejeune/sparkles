import { describe, expect, it } from 'vitest';
import { cn } from './utils';

describe('cn', () => {
  it('merges conditional classes and resolves conflicting Tailwind utilities', () => {
    const disabled = false;
    const active = true;
    expect(cn('px-2 py-1', 'px-4')).toBe('py-1 px-4');
    expect(
      cn('bg-surface text-foreground', disabled && 'opacity-50', active && 'bg-surface-2'),
    ).toBe('text-foreground bg-surface-2');
    expect(cn(undefined, null, '', ['rounded-sm', 'rounded-md'])).toBe('rounded-md');
  });
});
