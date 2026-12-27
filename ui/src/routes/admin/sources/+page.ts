import { redirect } from '@sveltejs/kit';
import { resolve } from '$app/paths';

/** The earlier address of the Sources pages. */
export const load = () => redirect(308, resolve('/sources'));
