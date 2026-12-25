<script lang="ts">
  // The shared reasoning mode as a small selector, with the profile of the modes that
  // derive at query time. A change applies to the next request of every page that uses it.
  import { PROFILE_CHOICES, REASONING_CHOICES } from '$lib/reasoning-choice';
  import { reasoningPref, type ReasoningPref } from '$lib/reasoning-pref.svelte';

  let {
    what,
    pref = reasoningPref,
  }: {
    /** What reads with the mode, for the accessible names: "Ask", "facets". */
    what: string;
    pref?: ReasoningPref;
  } = $props();

  const title = $derived(REASONING_CHOICES.find((c) => c.value === pref.mode)?.title ?? '');
</script>

<span class="reasoning">
  <label class="form-row" {title}>
    <span>Reasoning</span>
    <select class="select sm" bind:value={pref.mode} aria-label="Reasoning for {what}">
      {#each REASONING_CHOICES as c (c.value)}
        <option value={c.value} title={c.title}>{c.label}</option>
      {/each}
    </select>
  </label>
  {#if pref.queryTime}
    <select
      class="select sm"
      bind:value={pref.profile}
      aria-label="Rules for {what}"
      title="The rules a demand or auto read derives with"
    >
      {#each PROFILE_CHOICES as c (c.value)}
        <option value={c.value}>{c.label}</option>
      {/each}
    </select>
  {/if}
</span>

<style>
  .reasoning,
  label {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
</style>
