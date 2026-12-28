<script lang="ts">
  import { DropdownMenu as DropdownMenuPrimitive } from 'bits-ui';
  import type { Snippet } from 'svelte';
  import Icon from '$components/Icon.svelte';
  import { cn, type WithoutChildrenOrChild } from '$lib/utils';

  let {
    ref = $bindable(null),
    checked = $bindable(false),
    indeterminate = $bindable(false),
    class: className,
    children: childrenProp,
    ...restProps
  }: WithoutChildrenOrChild<DropdownMenuPrimitive.CheckboxItemProps> & {
    children?: Snippet;
  } = $props();
</script>

<DropdownMenuPrimitive.CheckboxItem
  bind:ref
  bind:checked
  bind:indeterminate
  data-slot="dropdown-menu-checkbox-item"
  class={cn(
    'tw:relative tw:flex tw:min-h-target tw:cursor-pointer tw:items-center tw:gap-sp-2 tw:rounded-sm tw:py-sp-1-5 tw:pr-sp-2 tw:pl-7 tw:text-base tw:font-medium tw:text-foreground tw:outline-none tw:select-none tw:data-[disabled]:pointer-events-none tw:data-[disabled]:opacity-50 tw:data-[highlighted]:bg-hover',
    className,
  )}
  {...restProps}
>
  {#snippet children({ checked: isChecked, indeterminate: isIndeterminate })}
    <span
      class="tw:pointer-events-none tw:absolute tw:left-sp-2 tw:flex tw:size-3.5 tw:items-center tw:justify-center"
    >
      {#if isIndeterminate}
        <span class="tw:h-0.5 tw:w-2.5 tw:rounded-full tw:bg-current"></span>
      {:else if isChecked}
        <Icon name="check" size={13} />
      {/if}
    </span>
    {@render childrenProp?.()}
  {/snippet}
</DropdownMenuPrimitive.CheckboxItem>
