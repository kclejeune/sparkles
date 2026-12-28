<script lang="ts">
  import type { Command as CommandPrimitive, Dialog as DialogPrimitive } from 'bits-ui';
  import type { Snippet } from 'svelte';
  import * as Dialog from '$components/ui/dialog';
  import { cn, type WithoutChildrenOrChild } from '$lib/utils';
  import Command from './command.svelte';

  let {
    open = $bindable(false),
    ref = $bindable(null),
    value = $bindable(''),
    title = 'Command Palette',
    description = 'Search commands and navigate the workspace',
    portalProps,
    showCloseButton = false,
    class: className,
    children,
    ...restProps
  }: WithoutChildrenOrChild<DialogPrimitive.RootProps> &
    WithoutChildrenOrChild<CommandPrimitive.RootProps> & {
      portalProps?: DialogPrimitive.PortalProps;
      title?: string;
      description?: string;
      showCloseButton?: boolean;
      class?: string;
      children?: Snippet;
    } = $props();
</script>

<Dialog.Root bind:open {...restProps}>
  <Dialog.Content
    {portalProps}
    {showCloseButton}
    class={cn(
      'tw:max-w-[min(560px,calc(100vw-2*var(--sp-4)))] tw:gap-0 tw:overflow-hidden tw:p-0',
      className,
    )}
  >
    <Dialog.Header class="tw:sr-only">
      <Dialog.Title>{title}</Dialog.Title>
      <Dialog.Description>{description}</Dialog.Description>
    </Dialog.Header>
    <Command bind:ref bind:value {...restProps}>
      {@render children?.()}
    </Command>
  </Dialog.Content>
</Dialog.Root>
