<script lang="ts">
  import { Select as SelectPrimitive } from 'bits-ui';
  import Icon from '$components/Icon.svelte';
  import { cn, type WithoutChildrenOrChild } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    ...restProps
  }: WithoutChildrenOrChild<SelectPrimitive.ScrollUpButtonProps> = $props();
</script>

<SelectPrimitive.ScrollUpButton
  bind:ref
  data-slot="select-scroll-up-button"
  class={cn('flex cursor-default items-center justify-center py-sp-1 text-faint', className)}
  {...restProps}
>
  <Icon name="chevronDown" size={14} class="rotate-180" />
</SelectPrimitive.ScrollUpButton>
