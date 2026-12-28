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
    'flex shrink-0 flex-col gap-sp-half border-b border-border px-sp-4 pt-sp-3 pb-sp-2-5 pr-sp-10',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
</div>
