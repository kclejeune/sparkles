<script lang="ts">
  import type { HTMLAttributes } from 'svelte/elements';
  import { cn, type WithElementRef } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    inset = false,
    children,
    ...restProps
  }: WithElementRef<HTMLAttributes<HTMLDivElement>> & {
    inset?: boolean;
  } = $props();
</script>

<div
  bind:this={ref}
  data-slot="dropdown-menu-label"
  data-inset={inset || undefined}
  class={cn(
    'tw:px-sp-2 tw:py-sp-1 tw:text-xs tw:font-semibold tw:text-faint',
    inset && 'tw:pl-7',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
</div>
