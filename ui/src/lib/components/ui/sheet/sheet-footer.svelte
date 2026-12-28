<script lang="ts">
  import type { HTMLAttributes } from 'svelte/elements';
  import { cn, type WithElementRef } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    children,
    ...restProps
  }: WithElementRef<HTMLAttributes<HTMLDivElement>> = $props();
</script>

<div
  bind:this={ref}
  data-slot="sheet-footer"
  class={cn(
    'tw:mt-auto tw:flex tw:shrink-0 tw:flex-row tw:items-center tw:justify-end tw:gap-sp-2 tw:border-t tw:border-border tw:bg-surface-2 tw:px-sp-4 tw:py-sp-2-5',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
</div>
