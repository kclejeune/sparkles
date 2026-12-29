<script lang="ts">
  // The watch button of the entity frame (ROADMAP item 619, U12 "Watches"). It shows whether
  // the caller watches this entity on this branch and graph, and opens a dialog to watch the
  // entity alone or with its asserted or inferred subtree, to an optional depth, to choose
  // whether the caller's own commits are mailed too, or to stop watching.
  // The server decides who may watch: an anonymous caller or a static token gets 403
  // `watch-needs-owner`, and the button then hides.
  import { ApiError, errorMessage } from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { routes } from '$lib/routes';
  import {
    createWatch,
    deleteWatch,
    findWatch,
    listWatches,
    parseDepth,
    scopeLabel,
    setMailOwn,
    type Watch,
    type WatchMail,
    type WatchScope,
  } from '$lib/watches';
  import { Generation, LatestRun } from '$lib/supersede';
  import { watchCount } from '$lib/watch-count.svelte';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';

  let {
    dataset,
    branch,
    graph,
    entity,
  }: { dataset: string; branch: string; graph: string | null; entity: string } = $props();

  let mine = $state<Watch[]>([]);
  let mail = $state<WatchMail | undefined>();
  /** false once the server says the caller cannot watch */
  let can = $state(true);
  let open = $state(false);
  let scope = $state<WatchScope>('entity');
  let depth = $state('');
  let mailOwn = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  /** Why the watches could not be read, so that `mine` does not say whether there are any. */
  let loadError = $state<string | null>(null);
  /** Whether `mine` is what the server holds for the entity shown, read without a failure. */
  let known = $state(false);
  const runs = new LatestRun();
  /**
   * The writes and the changes of entity, of which only the newest owns the dialog's state. A
   * write is not the newest after leaving its entity, even once the page is back on it.
   */
  const writes = new Generation();
  function claimWrite(): () => boolean {
    const run = writes.bump();
    return () => writes.isCurrent(run);
  }
  /** The entity, branch and graph shown, whose watches are read again after a write to them. */
  const shown = $derived(JSON.stringify([dataset, branch, graph, entity]));
  let was = '';

  async function load() {
    const owns = runs.claim('watches');
    try {
      const l = await listWatches({ dataset, entity, graph }, runs.signal('watches'));
      if (!owns()) return;
      mine = findWatch(l.watches, { dataset, branch, graph, entity });
      mail = l.mail;
      can = true;
      known = true;
      loadError = null;
    } catch (e) {
      if (!owns()) return;
      // no owner, or a server without watches: no button
      can = !(e instanceof ApiError && [403, 404, 405].includes(e.status));
      loadError = can ? errorMessage(e) : null;
      mine = [];
      known = false;
    }
  }

  $effect(() => {
    void [dataset, branch, graph, entity];
    if (shown !== was) {
      // nothing of the entity before stays, neither its watches nor the state of its writes
      was = shown;
      writes.bump();
      mine = [];
      known = false;
      loadError = null;
      error = null;
      busy = false;
    }
    void load();
    return () => runs.abortAll();
  });

  const parsed = $derived(scope === 'entity' ? undefined : parseDepth(depth));

  async function watch() {
    if (parsed === 'invalid' || !known) return;
    const at = shown;
    const owns = claimWrite();
    busy = true;
    error = null;
    try {
      await createWatch({
        dataset,
        branch,
        graph,
        entity,
        scope,
        depth: parsed,
        // left out, a watch that exists keeps what it has
        mailOwn: mailOwn || undefined,
      });
      if (at === shown) await load();
      void watchCount.refresh();
      toasts.push(
        'success',
        scope === 'entity' ? 'Watching this entity' : 'Watching this entity and its subtree',
        'Open Watches to see changes or stop watching.',
      );
      if (owns()) open = false;
    } catch (e) {
      if (owns()) error = errorMessage(e);
      else toasts.error('Could not watch the entity', e);
    } finally {
      if (owns()) busy = false;
    }
  }

  async function mailOwnOf(w: Watch, on: boolean) {
    const at = shown;
    const owns = claimWrite();
    busy = true;
    error = null;
    try {
      await setMailOwn(w, on);
    } catch (e) {
      if (owns()) error = errorMessage(e);
      else toasts.error('Could not change the watch', e);
    }
    // read again after a failure too, so the box shows what the server holds
    if (at === shown) await load();
    if (owns()) busy = false;
  }

  async function unwatch(w: Watch) {
    const at = shown;
    const owns = claimWrite();
    busy = true;
    error = null;
    try {
      await deleteWatch(w.id);
      if (at === shown) await load();
      void watchCount.refresh();
    } catch (e) {
      if (owns()) error = errorMessage(e);
      else toasts.error('Could not stop watching the entity', e);
    } finally {
      if (owns()) busy = false;
    }
  }
</script>

{#if can}
  <button
    class="btn sm ghost watch"
    aria-pressed={known ? mine.length > 0 : undefined}
    title={loadError !== null
      ? `Could not read your watches. ${loadError}`
      : mine.length
        ? `Watching: ${mine.map(scopeLabel).join(', ')}`
        : 'Be told of commits that change this entity'}
    onclick={() => {
      error = null;
      open = true;
    }}
    ><Icon name={loadError === null ? 'eye' : 'alert'} size={13} />
    {loadError !== null
      ? 'Watches not read'
      : mine.length
        ? 'Watching'
        : 'Watch'}{#if mine.some((w) => w.unread)}<span class="badge unread"
        >{mine.reduce((n, w) => n + w.unread, 0)}</span
      >{/if}</button
  >
{/if}

<Modal bind:open title="Watch this entity" width={460}>
  <div class="watch-dialog">
    <p class="faint mono iri">{entity}</p>
    {#if loadError !== null}
      <p class="error-box" role="alert">
        <strong>Could not read your watches.</strong>
        {loadError}
        <button class="btn sm" type="button" onclick={() => void load()}>Retry</button>
      </p>
    {/if}
    {#if mine.length}
      <ul class="current" aria-label="Your watches on this entity">
        {#each mine as w (w.id)}
          <li>
            <span>{scopeLabel(w)}</span>
            {#if w.unread}<span class="badge">{w.unread} unread</span>{/if}
            <span class="spacer"></span>
            {#if mail?.address}
              <label class="faint"
                ><input
                  type="checkbox"
                  checked={w.mailOwn}
                  disabled={busy}
                  onchange={(e) => mailOwnOf(w, e.currentTarget.checked)}
                /> Mail my commits</label
              >
            {/if}
            <button class="btn sm ghost" disabled={busy} onclick={() => unwatch(w)}
              >Stop watching</button
            >
          </li>
        {/each}
      </ul>
    {/if}
    <fieldset>
      <legend>Watch</legend>
      <label
        ><input type="radio" name="watch-scope" value="entity" bind:group={scope} /> This entity</label
      >
      <label
        ><input type="radio" name="watch-scope" value="subtree" bind:group={scope} /> Entity and subtree</label
      >
      <label
        ><input type="radio" name="watch-scope" value="inferred" bind:group={scope} /> Entity and inferred
        subtree</label
      >
      {#if scope !== 'entity'}
        <label class="depth"
          >Levels below it
          <input
            type="text"
            inputmode="numeric"
            placeholder="all"
            bind:value={depth}
            aria-invalid={parsed === 'invalid'}
          /></label
        >
        {#if parsed === 'invalid'}<p class="error">
            A whole number from 1 to 1000, or empty for all.
          </p>{/if}
        <p class="faint">
          The subtree follows rdfs:subClassOf, rdfs:subPropertyOf, skos:broader and skos:narrower as
          stated in this graph.
          {#if scope === 'inferred'}
            It also holds what the graph's kept classification places below the entity.{/if}
        </p>
      {/if}
      {#if mail?.address}
        <label><input type="checkbox" bind:checked={mailOwn} /> Also mail my own commits</label>
      {/if}
    </fieldset>
    <p class="faint">
      {#if mail?.address}
        Matches show under <a href={routes.watches()}>Watches</a> and are also mailed to {mail.address}.
      {:else}
        Matches show under <a href={routes.watches()}>Watches</a
        >.{#if mail?.channels && mail.why}{' '}They are not mailed: {mail.why}.{/if}
      {/if}
    </p>
    {#if error}<p class="error" role="alert">{error}</p>{/if}
  </div>
  {#snippet actions()}
    <button class="btn" onclick={() => (open = false)}>Done</button>
    <button class="btn primary" disabled={busy || !known || parsed === 'invalid'} onclick={watch}
      >Watch</button
    >
  {/snippet}
</Modal>

<style>
  .watch .unread {
    margin-left: var(--sp-1);
  }
  .watch-dialog {
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }
  .iri {
    overflow-wrap: anywhere;
    margin: 0;
  }
  .current {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--sp-1);
  }
  .current li {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
  }
  .spacer {
    flex: 1;
  }
  fieldset {
    border: 1px solid var(--border);
    border-radius: var(--r);
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
    padding: var(--sp-2) var(--sp-3);
  }
  .depth {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
  }
  .depth input {
    width: 6em;
  }
  .error {
    color: var(--danger);
    margin: 0;
  }
  p {
    margin: 0;
  }
</style>
