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
    'mt-auto flex shrink-0 flex-row items-center justify-end gap-sp-2 border-t border-border bg-surface-2 px-sp-4 py-sp-2-5',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
</div>
