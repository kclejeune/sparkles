import { resolve } from '$app/paths';

/** The app's base path without a trailing slash, such as `/ui`. */
export const base = resolve('/').replace(/\/$/, '');
