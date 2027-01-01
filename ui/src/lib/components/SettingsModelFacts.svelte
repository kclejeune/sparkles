<script lang="ts">
  // What the catalog says about a model that has its own options (C38 §4.4), and the
  // action that fills the options nothing sets yet. The action edits the form, so the
  // values are reviewed and saved like any other change, with `If-Match` and the locks.
  import { catalogFill, limitsText, priceText, type CatalogModel } from '$lib/api/models';
  import type { JsonObject, SettingsKind } from '$lib/settings';

  let {
    kind,
    effective,
    provider,
    model,
    entry,
    record,
    disabled = false,
    onfill,
  }: {
    kind: SettingsKind;
    /** The configuration the form gives, unsaved changes included. */
    effective: JsonObject;
    provider: string;
    model: string;
    entry: JsonObject;
    record: CatalogModel;
    disabled?: boolean;
    onfill: (next: JsonObject) => void;
  } = $props();

  let withPrices = $state(false);
  const fill = $derived(catalogFill(kind, effective, provider, model, entry, record));
  const values = $derived<JsonObject>({
    ...fill.limits,
    ...(withPrices && fill.pricing ? { pricing: fill.pricing } : {}),
  });
  const none = $derived(Object.keys(values).length === 0);
  const about = $derived(
    [limitsText(record), (record.capabilities ?? []).join(', ')].filter(Boolean).join(' · '),
  );
  const price = $derived(priceText(record));
</script>

<div class="facts" data-testid="catalog-facts">
  <p>
    <strong>{record.name}</strong>
    {#if record.status}
      <span class="badge {record.status === 'deprecated' ? 'warn' : ''}">{record.status}</span>
    {/if}
    {about}
  </p>
  {#if price}<p class="faint">Reference price: {price}.</p>{/if}
  <div class="fill">
    <button
      type="button"
      class="btn sm"
      disabled={disabled || none}
      title={disabled
        ? 'These options are locked or read-only'
        : none
          ? 'The options the catalog knows are set already, or locked'
          : 'Fill the options that are not set from the catalog, to review and save'}
      aria-label="Fill unset fields of {model}"
      onclick={() => onfill({ ...entry, ...values })}>Fill unset fields</button
    >
    {#if fill.pricing}
      <label>
        <input type="checkbox" bind:checked={withPrices} {disabled} /> Include reference prices
      </label>
    {:else if fill.pricingNote}
      <span class="faint">Prices are not filled. {fill.pricingNote}</span>
    {/if}
  </div>
</div>

<style>
  .facts {
    display: grid;
    gap: var(--sp-1);
    font-size: var(--fs-xs);
    color: var(--text-2);
    min-width: 0;
  }
  p {
    margin: 0;
  }
  .fill {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-1) var(--sp-2-5);
  }
  label {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-1);
  }
</style>
