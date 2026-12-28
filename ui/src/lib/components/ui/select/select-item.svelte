<script lang="ts">
  import { Select as SelectPrimitive } from 'bits-ui';
  import Icon from '$components/Icon.svelte';
  import { cn, type WithoutChild } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    value,
    label,
    children: childrenProp,
    ...restProps
  }: WithoutChild<SelectPrimitive.ItemProps> = $props();
</script>

<SelectPrimitive.Item
  bind:ref
  {value}
  {label}
  data-slot="select-item"
  class={cn(
    'tw:relative tw:flex tw:min-h-target tw:w-full tw:cursor-pointer tw:items-center tw:gap-sp-2 tw:rounded-sm tw:py-sp-1-5 tw:pr-7 tw:pl-sp-2 tw:text-base tw:font-medium tw:text-foreground tw:outline-none tw:select-none tw:data-[disabled]:pointer-events-none tw:data-[disabled]:opacity-50 tw:data-[highlighted]:bg-hover',
    className,
  )}
  {...restProps}
>
  {#snippet children({ selected, highlighted })}
    <span class="tw:min-w-0 tw:flex-1 tw:truncate">
      {#if childrenProp}
        {@render childrenProp({ selected, highlighted })}
      {:else}
        {label || value}
      {/if}
    </span>
    <span
      class="tw:pointer-events-none tw:absolute tw:right-sp-2 tw:flex tw:size-3.5 tw:items-center tw:justify-center tw:text-primary"
    >
      {#if selected}
        <Icon name="check" size={13} />
      {/if}
    </span>
  {/snippet}
</SelectPrimitive.Item>
