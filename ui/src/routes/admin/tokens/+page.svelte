<script lang="ts">
  import PageActions from '$components/PageActions.svelte';
  import { onMount, untrack } from 'svelte';
  import { LatestRun } from '$lib/supersede';
  import { errorMessage } from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import * as authApi from '$lib/auth-api';
  import { ALL_ACCESS, fmtExpires, principalKey, scopeSummary, type Scope } from '$lib/auth';
  import { fmtRelative } from '$lib/format';
  import ConfirmDangerModal from '$components/ConfirmDangerModal.svelte';
  import Icon from '$components/Icon.svelte';
  import Modal from '$components/Modal.svelte';
  import TokenScopeForm from '$components/TokenScopeForm.svelte';

  let tokens = $state<authApi.TokenInfo[]>([]);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let showAll = $state(false);

  let createOpen = $state(false);
  let name = $state('token');
  let expiresIn = $state('30d');
  let scope = $state<Scope>(ALL_ACCESS);
  let creating = $state(false);
  let created = $state<(authApi.TokenInfo & { token: string }) | null>(null);
  let copied = $state(false);

  const caller = $derived(
    auth.signedIn && !auth.rechecking && auth.error === null ? auth.who : null,
  );
  const admin = $derived(!!caller && auth.serverAdmin);
  const lists = new LatestRun();
  let lifetime: AbortSignal | undefined;
  let refusedList: string | null = null;

  // The HTTP client handles 401 before it returns to the page. A late refusal
  // must not invalidate a newer view or a replacement session.
  function tokenRequest(signal: AbortSignal, operation: 'list' | 'write') {
    return {
      signal,
      onUnauthorized: () => {
        if (signal.aborted) return;
        if (operation === 'list') refusedList = principalKey(caller);
        void auth.unauthorized();
      },
    };
  }

  async function refresh() {
    if (!caller || !lifetime || lifetime.aborted) return;
    const all = showAll && admin;
    const current = lists.claim('tokens');
    const signal = AbortSignal.any([lifetime, lists.signal('tokens')!]);
    const active = () => current() && !signal.aborted && all === showAll && (!all || admin);
    loading = true;
    loadError = null;
    tokens = [];
    try {
      const result = await authApi.listTokens(all, tokenRequest(signal, 'list'));
      if (active()) tokens = result;
    } catch (e) {
      if (active()) loadError = errorMessage(e);
    } finally {
      if (active()) loading = false;
    }
  }

  async function create() {
    const signal = lifetime;
    if (creating || !caller?.canMintTokens || !signal || signal.aborted) return;
    creating = true;
    try {
      const result = await authApi.mintToken(
        {
          name,
          datasets: scope.datasets,
          server: scope.server,
          expiresIn,
        },
        tokenRequest(signal, 'write'),
      );
      if (signal.aborted) return;
      created = result;
      createOpen = false;
      copied = false;
      await refresh();
    } catch (e) {
      if (!signal.aborted) toasts.error('Could not create the token', e);
    } finally {
      if (!signal.aborted) creating = false;
    }
  }

  // the token whose revocation waits for confirmation
  let revoking = $state<authApi.TokenInfo | null>(null);
  let revokeBusy = $state(false);
  let revokeError = $state<string | null>(null);

  async function revoke() {
    const t = revoking;
    const signal = lifetime;
    if (!t || revokeBusy || !caller || !signal || signal.aborted) return;
    revokeBusy = true;
    revokeError = null;
    try {
      await authApi.revokeToken(t.id, tokenRequest(signal, 'write'));
      if (signal.aborted) return;
      toasts.push('success', `Token ${t.name} revoked`);
      if (revoking === t) revoking = null;
      await refresh();
    } catch (e) {
      if (!signal.aborted) revokeError = `Could not revoke the token: ${errorMessage(e)}`;
    } finally {
      if (!signal.aborted) revokeBusy = false;
    }
  }

  async function copy() {
    const token = created;
    if (!token) return;
    try {
      await navigator.clipboard.writeText(token.token);
      if (created === token) copied = true;
    } catch {
      if (created === token) copied = false;
    }
  }

  const via = (v?: string) =>
    ({ api: 'API', ui: 'web UI', 'cli-loopback': 'CLI (browser)', 'cli-device': 'CLI (device)' })[
      v ?? ''
    ] ?? v;

  onMount(() => void auth.ensure());

  // A recheck ends the previous caller's work immediately, even if the same
  // account returns. Never carry a secret, a confirmation or the all-owner view over.
  $effect(() => {
    if (!caller) return;
    const page = new AbortController();
    lifetime = AbortSignal.any([auth.tenure, page.signal]);
    // A 401 triggers a caller check. If the same caller returns, wait for
    // an explicit refresh instead of looping between the list and whoami.
    if (refusedList === principalKey(caller)) {
      loadError = 'The server refused the request. Refresh to try again.';
    } else {
      untrack(() => void refresh());
    }
    refusedList = null;
    return () => {
      page.abort();
      lists.abortAll();
      tokens = [];
      loading = false;
      showAll = false;
      loadError = null;
      revoking = null;
      revokeBusy = false;
      revokeError = null;
      createOpen = false;
      creating = false;
      created = null;
      copied = false;
      name = 'token';
      expiresIn = '30d';
      scope = ALL_ACCESS;
      search = '';
    };
  });
  import { useCommands, useSearchField } from '$lib/launcher.svelte';
  let search = $state('');
  useSearchField('#token-search');
  useCommands(() => [
    { id: 'tokens.refresh', label: 'Refresh API tokens', run: refresh },
    {
      id: 'tokens.new',
      label: 'New token',
      active: () => !!caller?.canMintTokens,
      run: () => {
        createOpen = true;
      },
    },
  ]);
</script>

<svelte:head><title>API tokens | Sparkles</title></svelte:head>

<div class="page-container">
  <header class="page-head">
    <div>
      <h1>API tokens</h1>
      <p class="muted">
        Tokens let scripts and the <span class="mono">sparkles</span> CLI act as you. A token never has
        more access than you do, even if your access changes later.
      </p>
    </div>
    <PageActions>
      <input
        id="token-search"
        type="search"
        aria-label="Search tokens"
        placeholder="Search tokens"
        class="input"
        bind:value={search}
      />
      {#if admin}
        <label class="form-row">
          <input type="checkbox" bind:checked={showAll} onchange={refresh} /> All tokens
        </label>
      {/if}
      <button class="btn" onclick={refresh} disabled={loading || !caller}>
        <Icon name="refresh" size={14} /> Refresh
      </button>
      {#if caller?.canMintTokens}
        <button class="btn primary" data-primary onclick={() => (createOpen = true)}>
          <Icon name="plus" size={14} /> New token
        </button>
      {/if}
    </PageActions>
  </header>

  {#if !auth.enabled && auth.loaded}
    <div class="error-box">This server runs without authentication, so it has no tokens.</div>
  {:else if loadError}
    <div class="error-box"><strong>Could not load tokens.</strong> {loadError}</div>
  {/if}

  <section class="panel">
    <div class="scroll-x">
      <table class="data">
        <thead>
          <tr>
            <th>Name</th>
            <th>Id</th>
            <th>Scope</th>
            <th>Created</th>
            <th>Expires</th>
            <th>Last used</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {#each tokens.filter((t) => [t.name, t.id, t.owner].some((x) => x
                ?.toLowerCase()
                .includes(search.trim().toLowerCase()))) as t (t.id)}
            <tr>
              <td>
                <strong>{t.name}</strong>
                {#if t.static}<span class="badge">static</span>{/if}
                {#if t.client?.hostname}<div class="faint small">
                    {via(t.via)} · {t.client.hostname}
                  </div>{:else if t.via}<div class="faint small">{via(t.via)}</div>{/if}
                {#if showAll && t.owner}<div class="faint small">{t.owner}</div>{/if}
              </td>
              <td class="mono small">{t.id}</td>
              <td class="small">{t.static ? t.grants : scopeSummary(t.scope ?? {})}</td>
              <td class="small">{t.created ? fmtRelative(t.created) : '—'}</td>
              <td class="small" title={t.expires ?? ''}>{fmtExpires(t.expires)}</td>
              <td class="small">{t.lastUsed ? fmtRelative(t.lastUsed) : 'never'}</td>
              <td class="actions">
                {#if !t.static}
                  <button class="btn sm danger" onclick={() => (revoking = t)}>Revoke</button>
                {/if}
              </td>
            </tr>
          {:else}
            <tr>
              <td colspan="7" class="faint">
                {loading ? 'Loading…' : 'No tokens yet.'}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  </section>
</div>

<ConfirmDangerModal
  open={revoking != null}
  title="Revoke token?"
  confirmLabel="Revoke"
  busy={revokeBusy}
  error={revokeError}
  onclose={() => {
    revoking = null;
    revokeError = null;
  }}
  onconfirm={revoke}
>
  {#if revoking}
    <p>
      Revoke the token <strong>{revoking.name}</strong> (<span class="mono">{revoking.id}</span>)?
      Programs using it will stop working.
    </p>
  {/if}
</ConfirmDangerModal>

<Modal bind:open={createOpen} title="New API token" width={480}>
  <TokenScopeForm who={caller} bind:name bind:expiresIn bind:scope />
  {#snippet actions()}
    <button class="btn" onclick={() => (createOpen = false)}>Cancel</button>
    <button class="btn primary" onclick={create} disabled={creating || !name.trim()}>
      Create token
    </button>
  {/snippet}
</Modal>

<Modal open={created !== null} title="Your new token" width={520} onclose={() => (created = null)}>
  {#if created}
    <p class="muted small">
      Copy it now. <strong>It is shown only once.</strong> Use it as
      <span class="mono">Authorization: Bearer …</span> or with
      <span class="mono">sparkles auth login --token</span>.
    </p>
    <div class="secret">
      <code class="mono">{created.token}</code>
      <button class="btn sm" onclick={copy}>
        <Icon name={copied ? 'check' : 'copy'} size={13} />
        {copied ? 'Copied' : 'Copy'}
      </button>
    </div>
    <p class="faint small">{created.id} · expires {created.expires}</p>
  {/if}
  {#snippet actions()}
    <button class="btn primary" onclick={() => (created = null)}>Done</button>
  {/snippet}
</Modal>

<style>
  .small {
    font-size: var(--fs-sm);
  }
  .scroll-x {
    overflow-x: auto;
  }
  .actions {
    text-align: right;
  }
  .secret {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
  }
  .secret code {
    flex: 1;
    overflow-wrap: anywhere;
    user-select: all;
  }
</style>
