<script lang="ts">
  // The settings of the embedding map's Leiden colouring: the relations the run follows, its
  // resolution and seed, and the state of the run.
  import type { CommunityState } from '$lib/embedding-communities.svelte';

  let {
    state: s,
    onrun,
  }: {
    state: CommunityState;
    /** Run with the settings as they are. */
    onrun: () => void;
  } = $props();
</script>

<form
  class="communities"
  aria-label="Leiden communities"
  onsubmit={(e) => {
    e.preventDefault();
    onrun();
  }}
>
  <label class="field">
    Relations
    <select
      class="select"
      aria-label="Relations"
      bind:value={s.relations}
      onchange={() => {
        // typed predicates run once they are written
        if (s.relations !== 'predicates' || s.predicates.trim()) onrun();
      }}
    >
      <option value="all">Every relation</option>
      <option value="predicates">Predicates</option>
      {#each s.stored as name (name)}
        <option value="stored:{name}">{name}</option>
      {/each}
      {#if s.relations.startsWith('stored:') && !s.stored.includes(s.relations.slice(7))}
        <option value={s.relations}>{s.relations.slice(7)}</option>
      {/if}
    </select>
  </label>
  {#if s.relations === 'predicates'}
    <label class="field">
      Predicates
      <input
        class="input"
        aria-label="Community predicates"
        placeholder="foaf:knows ex:worksFor"
        bind:value={s.predicates}
      />
    </label>
  {/if}
  <label class="field">
    Resolution
    <input
      class="input num"
      type="number"
      min="0"
      step="any"
      aria-label="Resolution"
      bind:value={s.resolution}
    />
  </label>
  <label class="field">
    Seed
    <input class="input num" type="number" min="0" step="1" aria-label="Seed" bind:value={s.seed} />
  </label>
  <button class="btn sm" type="submit" disabled={s.running}>Run</button>
  <span class="state faint" role="status">
    {#if s.running}
      Finding communities{s.task?.message ? `: ${s.task.message}` : '…'}
    {:else if s.rows}
      {s.summary}
    {/if}
  </span>
  {#if s.task}
    <button class="btn sm" type="button" onclick={() => void s.cancel()}>Cancel</button>
  {/if}
  {#if s.error}<p class="err" role="alert">{s.error}</p>{/if}
</form>

<style>
  .communities {
    display: flex;
    flex-wrap: wrap;
    align-items: end;
    gap: 8px;
    margin-top: 6px;
  }
  .field {
    display: grid;
    gap: 2px;
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  .num {
    width: 6em;
  }
  .state {
    align-self: center;
  }
  .err {
    flex-basis: 100%;
    margin: 0;
    color: var(--danger);
  }
</style>
