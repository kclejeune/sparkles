// Source grants come from the catalog, separately from whoami. An action also
// belongs to the page that offered it, including the selected dataset branch.
import { page } from '$app/state';
import { onDestroy, untrack } from 'svelte';
import { app } from './app.svelte';
import { graphRestricted } from './auth';
import { auth } from './auth.svelte';

export function sourceLeases() {
  const location = () => JSON.stringify([page.url.pathname, page.url.searchParams.get('branch')]);
  const opened = untrack(location);
  let open = true;
  onDestroy(() => (open = false));
  return (may: () => boolean = () => true) => {
    const lease = auth.lease(null, null, () => open && location() === opened && may());
    return lease?.stands() ? lease : null;
  };
}

/** A retry may outlive the dialog, but must still target the same dataset. */
export function sourceTarget(
  ds: string,
  operation: 'load' | 'reload' | 'mirror',
  reviewedStay?: number | null,
  reviewedDatasetId?: string,
) {
  const need = operation === 'mirror' ? 'admin' : 'write';
  const stay = reviewedStay === undefined ? app.datasetStay(ds) : reviewedStay;
  const datasetId =
    reviewedDatasetId === undefined
      ? app.datasets.find((d) => d.name === ds)?.id
      : reviewedDatasetId;
  return () => () => {
    const currentId = app.datasets.find((d) => d.name === ds)?.id;
    if (
      stay === null ||
      stay !== app.datasetStay(ds) ||
      (datasetId !== undefined && currentId !== datasetId) ||
      auth.holder(ds, need) === null ||
      (operation !== 'load' && graphRestricted(auth.who, ds))
    )
      throw new Error('Your access to the dataset changed, so nothing was sent.');
  };
}
