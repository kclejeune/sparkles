<script lang="ts">
  import type { HTMLAttributes } from 'svelte/elements';
  import { cn, type WithElementRef } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    children,
    ...restProps
  }: WithElementRef<HTMLAttributes<HTMLSpanElement>> = $props();
</script>

<span
  bind:this={ref}
  data-slot="command-shortcut"
  class={cn(
    'ml-auto inline-flex h-[18px] items-center rounded-sm border border-border bg-surface px-1.5 font-code text-xs font-medium text-faint',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
</span>
