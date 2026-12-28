<script lang="ts" module>
  import { tv, type VariantProps } from 'tailwind-variants';

  export const kbdVariants = tv({
    base: 'tw:inline-flex tw:items-center tw:justify-center tw:rounded-sm tw:border tw:font-code tw:font-medium tw:leading-none tw:select-none',
    variants: {
      variant: {
        default: 'tw:border-border tw:bg-surface-2 tw:text-muted-foreground',
        subtle: 'tw:border-border/70 tw:bg-surface tw:text-faint',
        'on-primary': 'tw:border-on-spark/25 tw:bg-on-spark/10 tw:text-on-spark',
      },
      size: {
        xs: 'tw:min-w-[1.25rem] tw:px-1 tw:py-0.5 tw:text-[10px]',
        sm: 'tw:min-w-[1.35rem] tw:px-1.5 tw:py-0.5 tw:text-xs',
        md: 'tw:min-w-[1.6rem] tw:px-sp-1-5 tw:py-1 tw:text-sm',
      },
    },
    defaultVariants: {
      variant: 'default',
      size: 'sm',
    },
  });

  export type KbdVariant = VariantProps<typeof kbdVariants>['variant'];
  export type KbdSize = VariantProps<typeof kbdVariants>['size'];
</script>

<script lang="ts">
  import type { HTMLAttributes } from 'svelte/elements';
  import { isMacPlatform, keymap, shortcutSteps, type Binding } from '$lib/keymap';
  import { cn } from '$lib/utils';

  let {
    binding,
    chord,
    mac = isMacPlatform(),
    variant = 'default',
    size = 'sm',
    hideOnTouch = false,
    class: className,
    ...restProps
  }: HTMLAttributes<HTMLSpanElement> & {
    binding?: Binding;
    chord?: string;
    mac?: boolean;
    variant?: KbdVariant;
    size?: KbdSize;
    hideOnTouch?: boolean;
  } = $props();

  const resolvedChord = $derived(binding ? keymap[binding] : (chord ?? ''));
  const steps = $derived(resolvedChord ? shortcutSteps(resolvedChord, mac) : []);
</script>

{#if steps.length}
  <span
    data-slot="kbd-group"
    class={cn(
      'tw:inline-flex tw:items-center tw:gap-1 tw:align-middle',
      hideOnTouch && 'tw:[@media(pointer:coarse)]:hidden',
      className,
    )}
    {...restProps}
  >
    {#each steps as step, stepIndex (stepIndex)}
      {#if stepIndex > 0}
        <span class="tw:text-xs tw:text-faint tw:select-none" aria-hidden="true">then</span>
      {/if}
      <span class="tw:inline-flex tw:items-center tw:gap-0.5">
        {#each step as token, tokenIndex (tokenIndex)}
          <kbd data-slot="kbd" class={kbdVariants({ variant, size })}>{token}</kbd>
        {/each}
      </span>
    {/each}
  </span>
{/if}
