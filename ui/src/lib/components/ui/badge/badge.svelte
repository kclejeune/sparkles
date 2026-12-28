<script lang="ts" module>
  import type { VariantProps } from 'tailwind-variants';
  import { tv } from '$lib/utils';

  export const badgeVariants = tv({
    base: 'tw:inline-flex tw:h-[18px] tw:w-fit tw:shrink-0 tw:items-center tw:justify-center tw:gap-sp-1 tw:overflow-hidden tw:whitespace-nowrap tw:rounded-full tw:px-1.5 tw:text-sm tw:font-semibold tw:tabular-nums tw:transition-colors tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-ring tw:[&>svg]:pointer-events-none tw:[&>svg]:size-3',
    variants: {
      variant: {
        default: 'tw:bg-surface-3 tw:text-muted-foreground',
        spark: 'tw:bg-spark-soft tw:text-spark-ink',
        ok: 'tw:bg-ok-soft tw:text-ok',
        warn: 'tw:bg-warn-soft tw:text-warn',
        destructive: 'tw:bg-danger-soft tw:text-danger',
        inferred: 'tw:bg-inferred-soft tw:text-inferred',
        iri: 'tw:bg-iri/14 tw:text-iri',
        outline: 'tw:border tw:border-border tw:bg-transparent tw:text-muted-foreground',
      },
    },
    defaultVariants: {
      variant: 'default',
    },
  });

  export type BadgeVariant = VariantProps<typeof badgeVariants>['variant'];
</script>

<script lang="ts">
  import type { HTMLAnchorAttributes } from 'svelte/elements';
  import { cn, type WithElementRef } from '$lib/utils';

  let {
    ref = $bindable(null),
    href,
    class: className,
    variant = 'default',
    children,
    ...restProps
  }: WithElementRef<HTMLAnchorAttributes> & {
    variant?: BadgeVariant;
  } = $props();
</script>

<svelte:element
  this={href ? 'a' : 'span'}
  bind:this={ref}
  data-slot="badge"
  {href}
  class={cn(badgeVariants({ variant }), href && 'tw:no-underline tw:hover:underline', className)}
  {...restProps}
>
  {@render children?.()}
</svelte:element>
