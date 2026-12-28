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
  class="flex h-10 items-center gap-sp-2 border-b border-border px-sp-3"
>
  <Icon name="search" size={14} class="shrink-0 text-faint" />
  <CommandPrimitive.Input
    bind:ref
    bind:value
    data-slot="command-input"
    class={cn(
      'flex h-full w-full min-w-0 bg-transparent text-base text-foreground outline-none placeholder:text-faint disabled:cursor-not-allowed disabled:opacity-50',
      className,
    )}
    {...restProps}
  />
</div>
