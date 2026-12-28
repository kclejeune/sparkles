import { clsx, type ClassValue } from 'clsx';
import { extendTailwindMerge } from 'tailwind-merge';
import { createTV } from 'tailwind-variants';

export const twMerge = extendTailwindMerge({
  prefix: 'tw',
  extend: {
    theme: {
      spacing: [
        'ctl',
        'ctl-sm',
        'target',
        'gutter',
        'gap',
        'sp-half',
        'sp-1',
        'sp-1-5',
        'sp-2',
        'sp-2-5',
        'sp-3',
        'sp-4',
        'sp-5',
        'sp-6',
        'sp-8',
        'sp-10',
      ],
      text: ['md'],
      shadow: ['popover', 'modal'],
      font: ['code'],
    },
  },
});

export const tv = createTV({ twMerge });

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type WithoutChild<T> = T extends { child?: any } ? Omit<T, 'child'> : T;
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type WithoutChildren<T> = T extends { children?: any } ? Omit<T, 'children'> : T;
export type WithoutChildrenOrChild<T> = WithoutChildren<WithoutChild<T>>;
export type WithElementRef<T, U extends HTMLElement = HTMLElement> = T & { ref?: U | null };
