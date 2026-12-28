<script lang="ts">
  import { Select as SelectPrimitive } from 'bits-ui';
  import Icon from '$components/Icon.svelte';
  import { cn, type WithoutChild } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    size = 'default',
    children,
    ...restProps
  }: WithoutChild<SelectPrimitive.TriggerProps> & {
    size?: 'default' | 'sm';
  } = $props();
</script>

<SelectPrimitive.Trigger
  bind:ref
  data-slot="select-trigger"
  data-size={size}
  class={cn(
    'tw:inline-flex tw:min-w-0 tw:max-w-full tw:cursor-pointer tw:items-center tw:justify-between tw:gap-sp-2 tw:whitespace-nowrap tw:rounded-md tw:border tw:border-input tw:bg-surface tw:px-sp-2 tw:text-foreground tw:transition-colors tw:hover:border-border-strong tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-ring tw:disabled:cursor-not-allowed tw:disabled:bg-surface-2 tw:disabled:text-muted-foreground tw:aria-[invalid=true]:border-danger tw:data-[placeholder]:text-faint tw:data-[size=default]:h-ctl tw:data-[size=default]:text-base tw:data-[size=sm]:h-ctl-sm tw:data-[size=sm]:text-sm tw:[&>span]:truncate',
    className,
  )}
  {...restProps}
>
  <span class="tw:min-w-0 tw:truncate">{@render children?.()}</span>
  <Icon name="chevronDown" size={14} class="tw:shrink-0 tw:text-faint" />
</SelectPrimitive.Trigger>
