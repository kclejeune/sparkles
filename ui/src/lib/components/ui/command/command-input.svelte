<script lang="ts">
  import { Command as CommandPrimitive } from 'bits-ui';
  import Icon from '$components/Icon.svelte';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    value = $bindable(''),
    class: className,
    ...restProps
  }: CommandPrimitive.InputProps = $props();
</script>

<div
  data-slot="command-input-wrapper"
  class="tw:flex tw:h-10 tw:items-center tw:gap-sp-2 tw:border-b tw:border-border tw:px-sp-3"
>
  <Icon name="search" size={14} class="tw:shrink-0 tw:text-faint" />
  <CommandPrimitive.Input
    bind:ref
    bind:value
    data-slot="command-input"
    class={cn(
      'tw:flex tw:h-full tw:w-full tw:min-w-0 tw:rounded-sm tw:bg-transparent tw:text-base tw:text-foreground tw:placeholder:text-faint tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:-outline-offset-2 tw:focus-visible:outline-ring tw:disabled:cursor-not-allowed tw:disabled:opacity-50',
      className,
    )}
    {...restProps}
  />
</div>
