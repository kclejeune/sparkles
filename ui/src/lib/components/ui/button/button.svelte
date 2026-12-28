<script lang="ts" module>
  import type { HTMLAnchorAttributes, HTMLButtonAttributes } from 'svelte/elements';
  import type { VariantProps } from 'tailwind-variants';
  import { tv, type WithElementRef } from '$lib/utils';

  export const buttonVariants = tv({
    base: 'tw:inline-flex tw:shrink-0 tw:cursor-pointer tw:items-center tw:justify-center tw:gap-sp-1-5 tw:whitespace-nowrap tw:rounded-md tw:font-medium tw:leading-none tw:select-none tw:transition-colors tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-ring tw:disabled:pointer-events-none tw:disabled:opacity-50 tw:aria-disabled:pointer-events-none tw:aria-disabled:opacity-50 tw:[&_svg]:pointer-events-none tw:[&_svg]:shrink-0',
    variants: {
      variant: {
        default:
          'tw:border tw:border-transparent tw:bg-primary tw:font-semibold tw:text-primary-foreground tw:hover:brightness-106 tw:disabled:bg-surface-3 tw:disabled:text-muted-foreground tw:disabled:opacity-100',
        secondary:
          'tw:border tw:border-border tw:bg-surface tw:text-foreground tw:hover:border-border-strong tw:hover:bg-surface-2 tw:active:bg-surface-3',
        outline:
          'tw:border tw:border-border tw:bg-surface tw:text-foreground tw:hover:border-border-strong tw:hover:bg-surface-2 tw:active:bg-surface-3',
        ghost:
          'tw:border tw:border-transparent tw:bg-transparent tw:text-foreground tw:hover:bg-hover tw:active:bg-active',
        destructive:
          'tw:border tw:border-transparent tw:bg-destructive tw:font-semibold tw:text-destructive-foreground tw:hover:bg-destructive-hover tw:active:bg-destructive-pressed tw:disabled:bg-surface-3 tw:disabled:text-muted-foreground tw:disabled:opacity-100',
        'destructive-outline':
          'tw:border tw:border-border tw:bg-surface tw:text-danger tw:hover:border-danger/40 tw:hover:bg-danger-soft',
        link: 'tw:h-auto tw:border-0 tw:bg-transparent tw:px-0 tw:text-iri tw:underline-offset-2 tw:hover:underline',
      },
      size: {
        default: 'tw:h-ctl tw:px-sp-3 tw:text-base',
        sm: 'tw:h-ctl-sm tw:px-sp-2 tw:text-sm',
        lg: 'tw:h-9 tw:px-sp-4 tw:text-md',
        icon: 'tw:h-ctl tw:w-ctl tw:p-0',
        'icon-sm': 'tw:h-ctl-sm tw:w-ctl-sm tw:p-0',
      },
    },
    defaultVariants: {
      variant: 'secondary',
      size: 'default',
    },
  });

  export type ButtonVariant = VariantProps<typeof buttonVariants>['variant'];
  export type ButtonSize = VariantProps<typeof buttonVariants>['size'];

  export type ButtonProps = WithElementRef<HTMLButtonAttributes> &
    WithElementRef<HTMLAnchorAttributes> & {
      variant?: ButtonVariant;
      size?: ButtonSize;
    };
</script>

<script lang="ts">
  import { cn } from '$lib/utils';

  let {
    class: className,
    variant = 'secondary',
    size = 'default',
    ref = $bindable(null),
    href = undefined,
    type = 'button',
    disabled,
    children,
    ...restProps
  }: ButtonProps = $props();
</script>

{#if href}
  <a
    bind:this={ref}
    data-slot="button"
    class={cn(buttonVariants({ variant, size }), 'tw:no-underline', className)}
    href={disabled ? undefined : href}
    aria-disabled={disabled}
    role={disabled ? 'link' : undefined}
    tabindex={disabled ? -1 : undefined}
    {...restProps}
  >
    {@render children?.()}
  </a>
{:else}
  <button
    bind:this={ref}
    data-slot="button"
    class={cn(buttonVariants({ variant, size }), className)}
    {type}
    {disabled}
    {...restProps}
  >
    {@render children?.()}
  </button>
{/if}
