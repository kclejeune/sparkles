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
  data-slot="dialog-footer"
  class={cn(
    'tw:-mx-sp-4 tw:-mb-sp-4 tw:mt-sp-1 tw:flex tw:flex-col-reverse tw:gap-sp-2 tw:rounded-b-lg tw:border-t tw:border-border tw:bg-surface-2 tw:px-sp-4 tw:py-sp-3 tw:sm:flex-row tw:sm:justify-end',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
</div>
