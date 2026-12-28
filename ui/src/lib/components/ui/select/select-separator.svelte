<script lang="ts">
  import type { Separator as SeparatorPrimitive } from 'bits-ui';
  import { Separator } from '$components/ui/separator';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    ...restProps
  }: SeparatorPrimitive.RootProps = $props();
</script>

<Separator
  bind:ref
  data-slot="select-separator"
  class={cn('tw:pointer-events-none tw:-mx-sp-1 tw:my-sp-1 tw:h-px tw:bg-border', className)}
  {...restProps}
/>
