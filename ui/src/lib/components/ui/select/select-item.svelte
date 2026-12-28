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
    'relative flex min-h-target w-full cursor-pointer items-center gap-sp-2 rounded-sm py-sp-1-5 pr-7 pl-sp-2 text-base font-medium text-foreground outline-none select-none data-[disabled]:pointer-events-none data-[disabled]:opacity-50 data-[highlighted]:bg-hover',
    className,
  )}
  {...restProps}
>
  {#snippet children({ selected, highlighted })}
    <span class="min-w-0 flex-1 truncate">
      {#if childrenProp}
        {@render childrenProp({ selected, highlighted })}
      {:else}
        {label || value}
      {/if}
    </span>
    <span
      class="pointer-events-none absolute right-sp-2 flex size-3.5 items-center justify-center text-primary"
    >
      {#if selected}
        <Icon name="check" size={13} />
      {/if}
    </span>
  {/snippet}
</SelectPrimitive.Item>
