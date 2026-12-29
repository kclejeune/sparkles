<script lang="ts" module>
  import type { VariantProps } from 'tailwind-variants';
  import { tv } from '$lib/utils';

  export const tabsListVariants = tv({
    base: 'tw:inline-flex tw:min-w-0 tw:max-w-full tw:items-stretch tw:overflow-x-auto',
    variants: {
      variant: {
        // a fade marks the tabs off screen (lib/tabstrip.ts), as in `.tabs`
        underline: 'tw:[scrollbar-width:none] tw:gap-sp-half tw:border-b tw:border-border',
        segmented:
          'tw:w-fit tw:gap-0.5 tw:rounded-md tw:border tw:border-border tw:bg-surface-2 tw:p-0.5',
      },
    },
    defaultVariants: {
      variant: 'underline',
    },
  });

  export type TabsVariant = VariantProps<typeof tabsListVariants>['variant'];
</script>

<script lang="ts">
  import { Tabs as TabsPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    variant = 'underline',
    class: className,
    ...restProps
  }: TabsPrimitive.ListProps & {
    variant?: TabsVariant;
  } = $props();
</script>

<TabsPrimitive.List
  bind:ref
  data-slot="tabs-list"
  data-variant={variant}
  class={cn(tabsListVariants({ variant }), className)}
  {...restProps}
/>
