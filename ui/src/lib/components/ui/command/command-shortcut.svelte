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
    'tw:ml-auto tw:inline-flex tw:h-[18px] tw:items-center tw:rounded-sm tw:border tw:border-border tw:bg-surface tw:px-1.5 tw:font-code tw:text-xs tw:font-medium tw:text-faint',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
</span>
