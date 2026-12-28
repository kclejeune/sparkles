<script lang="ts" module>
  import { tv, type VariantProps } from 'tailwind-variants';

  export const tabsListVariants = tv({
    base: 'inline-flex min-w-0 max-w-full items-stretch overflow-x-auto',
    variants: {
      variant: {
        underline: 'gap-sp-half border-b border-border',
        segmented: 'w-fit gap-0.5 rounded-md border border-border bg-surface-2 p-0.5',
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
