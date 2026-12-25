<script lang="ts">
  // The quads a write adds and removes, each as the exact N-Quads statement, to copy one at
  // a time or a list at once.
  import { errorMessage } from '$lib/api';
  import { statementOf, type Facts } from '$lib/consequences';
  import { fmtInt } from '$lib/format';
  import Icon from './Icon.svelte';
  import ReviewPage from './ReviewPage.svelte';

  let { facts }: { facts: Facts } = $props();

  const groups = $derived([
    { key: 'removed', title: 'Removed facts', sign: '−', quads: facts.removed },
    { key: 'added', title: 'Added facts', sign: '+', quads: facts.added },
  ]);
  const complete = $derived(facts.total === facts.added.length + facts.removed.length);

  // said beside the button, since the drawer covers the page's toasts
  let note = $state('');
  async function copy(text: string, what: string) {
    try {
      await navigator.clipboard.writeText(text);
      note = `Copied ${what}.`;
    } catch (e) {
      note = `Could not copy ${what}. ${errorMessage(e)}`;
    }
  }
</script>

<p class="note faint" role="status">{note}</p>
{#if complete && !facts.total}
  <p>The write changes no facts.</p>
{:else}
  {#each groups as g (g.key)}
    <section aria-label={g.title}>
      <div class="head">
        <h3>{g.title}</h3>
        <span class="count-badge">{fmtInt(g.quads.length)}{complete ? '' : ' listed'}</span>
        <span class="spacer"></span>
        {#if g.quads.length}
          <button
            type="button"
            class="btn ghost sm"
            onclick={() =>
              copy(
                g.quads.map((q) => statementOf(q) + '\n').join(''),
                `the listed ${g.title.toLowerCase()} as N-Quads`,
              )}><Icon name="copy" size={12} /> Copy N-Quads</button
          >
        {/if}
      </div>
      {#if g.quads.length}
        <ReviewPage items={g.quads} label={g.title}>
          {#snippet children(visible)}
            <ul>
              {#each visible as q, i (i)}
                {@const text = statementOf(q)}
                <li class={g.key}>
                  <span class="mono"><span aria-hidden="true">{g.sign}</span> {text}</span>
                  <button
                    type="button"
                    class="btn ghost icon sm"
                    aria-label="Copy {text}"
                    title="Copy as N-Quads"
                    onclick={() => copy(text, 'the fact')}><Icon name="copy" size={12} /></button
                  >
                </li>
              {/each}
            </ul>
          {/snippet}
        </ReviewPage>
      {:else}
        <p class="faint">{complete ? 'None.' : 'None among the listed changes.'}</p>
      {/if}
    </section>
  {/each}
{/if}

<style>
  .note {
    margin: 0;
    font-size: var(--fs-sm);
  }
  .head {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
  }
  ul {
    list-style: none;
    margin: 4px 0 0;
    padding: 0;
    display: grid;
    gap: 2px;
  }
  li {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--sp-2);
    padding: 2px 6px;
    border-radius: var(--r-sm);
  }
  li .mono {
    min-width: 0;
    overflow-wrap: anywhere;
    white-space: pre-wrap;
    font-size: var(--fs-sm);
  }
  .added {
    background: var(--added-soft);
  }
  .removed {
    background: var(--removed-soft);
  }
</style>
