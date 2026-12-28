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
    'inline-flex min-w-0 max-w-full cursor-pointer items-center justify-between gap-sp-2 whitespace-nowrap rounded-md border border-input bg-surface px-sp-2 text-foreground transition-colors hover:border-border-strong focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring disabled:cursor-not-allowed disabled:bg-surface-2 disabled:text-muted-foreground aria-[invalid=true]:border-danger data-[placeholder]:text-faint data-[size=default]:h-ctl data-[size=default]:text-base data-[size=sm]:h-ctl-sm data-[size=sm]:text-sm [&>span]:truncate',
    className,
  )}
  {...restProps}
>
  <span class="min-w-0 truncate">{@render children?.()}</span>
  <Icon name="chevronDown" size={14} class="shrink-0 text-faint" />
</SelectPrimitive.Trigger>
