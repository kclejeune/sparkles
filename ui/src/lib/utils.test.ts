import { describe, expect, it } from 'vitest';
import { cn, tv } from './utils';

describe('cn', () => {
  it('merges conditional classes and resolves conflicting tw: Tailwind utilities', () => {
    const disabled = false;
    const active = true;
    expect(cn('tw:px-2 tw:py-1', 'tw:px-4')).toBe('tw:py-1 tw:px-4');
    expect(
      cn(
        'tw:bg-surface tw:text-foreground',
        disabled && 'tw:opacity-50',
        active && 'tw:bg-surface-2',
      ),
    ).toBe('tw:text-foreground tw:bg-surface-2');
    expect(cn(undefined, null, '', ['tw:rounded-sm', 'tw:rounded-md'])).toBe('tw:rounded-md');
  });

  it('resolves custom Sparkles sp-*, ctl, ctl-sm, and target spacing overrides', () => {
    // Matches CommandDialog overriding Dialog.Content's p-sp-4 and gap-sp-3
    expect(cn('tw:p-sp-4 tw:gap-sp-3', 'tw:p-0 tw:gap-0')).toBe('tw:p-0 tw:gap-0');
    expect(cn('tw:px-sp-3 tw:py-sp-1-5', 'tw:px-sp-2 tw:py-0')).toBe('tw:px-sp-2 tw:py-0');
    expect(cn('tw:h-ctl tw:w-ctl', 'tw:h-ctl-sm tw:w-ctl-sm')).toBe('tw:h-ctl-sm tw:w-ctl-sm');
    expect(cn('tw:h-ctl', 'tw:h-9')).toBe('tw:h-9');
    expect(cn('tw:min-h-target', 'tw:min-h-8')).toBe('tw:min-h-8');
    expect(cn('tw:-mx-sp-1 tw:my-sp-1', 'tw:mx-0 tw:my-2')).toBe('tw:mx-0 tw:my-2');
    expect(cn('tw:top-sp-3 tw:right-sp-3', 'tw:top-sp-2-5')).toBe('tw:right-sp-3 tw:top-sp-2-5');
  });

  it('preserves text color when merging custom text-md size and merges custom shadow/font tokens', () => {
    expect(cn('tw:text-foreground', 'tw:text-md')).toBe('tw:text-foreground tw:text-md');
    expect(cn('tw:text-base', 'tw:text-md')).toBe('tw:text-md');
    expect(cn('tw:shadow-popover', 'tw:shadow-modal')).toBe('tw:shadow-modal');
    expect(cn('tw:font-sans', 'tw:font-code')).toBe('tw:font-code');
  });

  it('leaves legacy unprefixed Sparkles classes untouched', () => {
    expect(cn('grid p-4', 'tw:p-0')).toBe('grid p-4 tw:p-0');
  });

  it('shares the custom twMerge configuration with tv()', () => {
    const sample = tv({
      base: 'tw:inline-flex tw:px-sp-3 tw:gap-sp-1-5',
      variants: {
        size: {
          compact: 'tw:h-ctl-sm tw:px-sp-2 tw:gap-0',
          lg: 'tw:h-9 tw:px-sp-4 tw:text-md',
        },
      },
    });
    expect(sample({ size: 'compact' })).toBe('tw:inline-flex tw:h-ctl-sm tw:px-sp-2 tw:gap-0');
    expect(sample({ size: 'lg' })).toBe(
      'tw:inline-flex tw:gap-sp-1-5 tw:h-9 tw:px-sp-4 tw:text-md',
    );
  });
});
