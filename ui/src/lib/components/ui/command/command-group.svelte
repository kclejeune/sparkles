<script lang="ts">
  import { Command as CommandPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    heading,
    children,
    ...restProps
  }: CommandPrimitive.GroupProps & {
    heading?: string;
  } = $props();
</script>

<CommandPrimitive.Group
  bind:ref
  data-slot="command-group"
  class={cn('tw:overflow-hidden tw:text-foreground', className)}
  {...restProps}
>
  {#if heading}
    <CommandPrimitive.GroupHeading
      data-slot="command-group-heading"
      class="tw:px-sp-2 tw:py-sp-1 tw:text-xs tw:font-semibold tw:text-faint"
    >
      {heading}
    </CommandPrimitive.GroupHeading>
  {/if}
  <CommandPrimitive.GroupItems data-slot="command-group-items">
    {@render children?.()}
  </CommandPrimitive.GroupItems>
</CommandPrimitive.Group>
