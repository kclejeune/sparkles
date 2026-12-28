<script lang="ts" module>
  import type { HTMLAnchorAttributes, HTMLButtonAttributes } from 'svelte/elements';
  import { tv, type VariantProps } from 'tailwind-variants';
  import type { WithElementRef } from '$lib/utils';

  export const buttonVariants = tv({
    base: 'inline-flex shrink-0 cursor-pointer items-center justify-center gap-sp-1-5 whitespace-nowrap rounded-md font-medium leading-none select-none transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring disabled:pointer-events-none disabled:opacity-50 aria-disabled:pointer-events-none aria-disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0',
    variants: {
      variant: {
        default:
          'border border-transparent bg-primary font-semibold text-primary-foreground hover:brightness-106 disabled:bg-surface-3 disabled:text-muted-foreground disabled:opacity-100',
        secondary:
          'border border-border bg-surface text-foreground hover:border-border-strong hover:bg-surface-2 active:bg-surface-3',
        outline:
          'border border-border bg-surface text-foreground hover:border-border-strong hover:bg-surface-2 active:bg-surface-3',
        ghost:
          'border border-transparent bg-transparent text-foreground hover:bg-hover active:bg-active',
        destructive:
          'border border-transparent bg-destructive font-semibold text-destructive-foreground hover:bg-destructive-hover active:bg-destructive-pressed disabled:bg-surface-3 disabled:text-muted-foreground disabled:opacity-100',
        'destructive-outline':
          'border border-border bg-surface text-danger hover:border-danger/40 hover:bg-danger-soft',
        link: 'h-auto border-0 bg-transparent px-0 text-iri underline-offset-2 hover:underline',
      },
      size: {
        default: 'h-ctl px-sp-3 text-base',
        sm: 'h-ctl-sm px-sp-2 text-sm',
        lg: 'h-9 px-sp-4 text-md',
        icon: 'h-ctl w-ctl p-0',
        'icon-sm': 'h-ctl-sm w-ctl-sm p-0',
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
    class={cn(buttonVariants({ variant, size }), 'no-underline', className)}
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
