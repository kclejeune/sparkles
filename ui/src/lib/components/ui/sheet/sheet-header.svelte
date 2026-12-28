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
  data-slot="sheet-header"
  class={cn(
    'tw:flex tw:shrink-0 tw:flex-col tw:gap-sp-half tw:border-b tw:border-border tw:px-sp-4 tw:pt-sp-3 tw:pb-sp-2-5 tw:pr-sp-10',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
</div>
