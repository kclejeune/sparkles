<script lang="ts">
  // The GraphQL page (docs/specs/C03-graphql/SPEC.md, section 14.2): a playground that runs
  // queries and mutations, the dataset's API schema, and the configuration that generates it.
  // Each belongs to one branch, which the URL names with the dataset and the tab. A mutation
  // can be previewed, and its preview commits only while the head is the reviewed one.
  import { onDestroy, untrack } from 'svelte';
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import * as api from '$lib/api';
  import { app } from '$lib/app.svelte';
  import { useAskTarget } from '$lib/ask-thread.svelte';
  import { principalKey } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import { branchParam, MAIN, onBranch } from '$lib/branches';
  import { starter, type FieldDef } from '$lib/graphql';
  import { previewMutation } from '$lib/graphql-api';
  import { GraphqlConfigState } from '$lib/graphql-config.svelte';
  import { GraphqlPageState, type GraphqlReasoning } from '$lib/graphql-page.svelte';
  import { formatShortcut, keymap } from '$lib/keymap';
  import { REASONING_CHOICES } from '$lib/reasoning-choice';
  import { reasoningPref } from '$lib/reasoning-pref.svelte';
  import type { Revision } from '$lib/reviewed-revision';
  import { branchRevision } from '$lib/validation-overlay';
  import GraphqlConfigPanel from '$components/GraphqlConfigPanel.svelte';
  import GraphqlEditor from '$components/GraphqlEditor.svelte';
  import GraphqlResult from '$components/GraphqlResult.svelte';
  import GraphqlSchemaBrowser from '$components/GraphqlSchemaBrowser.svelte';
  import Icon from '$components/Icon.svelte';
  import ReviewedWrite from '$components/ReviewedWrite.svelte';
  import SubTabs from '$components/SubTabs.svelte';

  type Tab = 'playground' | 'schema' | 'config';
  const TABS: { id: Tab; label: string; icon: string }[] = [
    { id: 'playground', label: 'Playground', icon: 'play' },
    { id: 'schema', label: 'Schema', icon: 'code' },
    { id: 'config', label: 'Configuration', icon: 'sliders' },
  ];

  const ds = $derived(app.current);
  const branch = $derived(branchParam(page.url.searchParams.get('branch')));
  const target = $derived(ds ? onBranch(ds, branch) : '');
  const tab = $derived(
    TABS.find((t) => t.id === page.url.searchParams.get('tab'))?.id ?? 'playground',
  );
  // drafts, answers and edits belong to the caller who made them
  const caller = $derived(principalKey(auth.who));
  const canWrite = $derived(!!ds && auth.can(ds, 'write'));
  // an unknown caller is not offered the editor
  const canAdmin = $derived(!!ds && !!auth.who && !auth.error && auth.can(ds, 'admin'));

  $effect.pre(() => {
    const urlDs = page.url.searchParams.get('ds');
    untrack(() => {
      if (urlDs && urlDs !== app.current) app.setDataset(urlDs);
    });
  });

  const ctrl = new GraphqlPageState();
  const config = new GraphqlConfigState();
  /** The shared mode when it derives while it reads, which the endpoint does not. */
  const unavailable = $derived(
    reasoningPref.queryTime
      ? REASONING_CHOICES.find((c) => c.value === reasoningPref.mode)?.label
      : undefined,
  );
  useAskTarget(() => ({ branch }));
  $effect(() => {
    const t = target;
    const who = caller;
    if (!auth.loaded) return;
    untrack(() => {
      preview = null;
      ctrl.setTarget(t, who);
    });
  });
  // the configuration is read when its tab first shows a target, and another caller's edits
  // leave the page at once
  $effect(() => {
    const t = tab === 'config' ? target : null;
    const who = caller;
    if (!auth.loaded) return;
    untrack(() => {
      if (t !== null) config.setTarget(t, who);
      else if (!config.belongsTo(who)) config.setTarget('', who);
    });
  });
  onDestroy(() => {
    ctrl.destroy();
    config.destroy();
  });

  let branches = $state.raw<{ ds: string; list: api.Branch[] } | null>(null);
  $effect(() => {
    const name = ds;
    void caller;
    branches = null;
    if (!name) return;
    const c = new AbortController();
    api
      .branches(name, c.signal)
      .then((l) => {
        if (!c.signal.aborted) branches = { ds: name, list: l.branches };
      })
      // a server without branches has only main
      .catch(() => {});
    return () => c.abort();
  });
  const branchNames = $derived.by(() => {
    const names = branches && branches.ds === ds ? branches.list.map((b) => b.name) : [MAIN];
    return names.includes(branch ?? MAIN) ? names : [...names, branch ?? MAIN];
  });

  function go(change: { tab?: Tab; branch?: string }) {
    const q = new URLSearchParams(page.url.search);
    if (ds) q.set('ds', ds);
    const set = (k: string, v: string, none: string) => (v === none ? q.delete(k) : q.set(k, v));
    if (change.tab) set('tab', change.tab, 'playground');
    if (change.branch) set('branch', change.branch, MAIN);
    return goto(`${resolve('/graphql')}?${q}`, { reset: false });
  }

  let editor: GraphqlEditor | undefined = $state();
  let preview = $state.raw<{ target: string; opener: HTMLElement | null } | null>(null);
  const mutation = $derived(ctrl.operation?.kind === 'mutation');
  const denied = $derived(mutation && !canWrite ? `Mutations need write access to /${ds}.` : null);
  const ready = $derived(ctrl.schema.status === 'ready');

  async function run(revision?: Revision) {
    if (denied || !ready || ctrl.running) return;
    ctrl.persist();
    editor?.showError();
    const a = await ctrl.run(revision);
    if (!a) return;
    const at = a.errors.find((e) => e.line);
    if (at) editor?.showError(at.line, at.column);
    if (a.receipt) void app.refreshDatasets();
  }

  function tryField(kind: 'query' | 'mutation', field: FieldDef) {
    if (!ctrl.api) return;
    ctrl.use(starter(ctrl.api, kind, field));
    void go({ tab: 'playground' });
  }
</script>

<svelte:head><title>GraphQL{ds ? ` · ${ds}` : ''} | Sparkles</title></svelte:head>

<div class="page-container">
  <header class="page-head">
    <div>
      <h1>GraphQL</h1>
      <p class="muted">Query and change a dataset through the GraphQL schema mapped onto it.</p>
    </div>
  </header>
  {#if !ds}
    <p class="muted">Choose a dataset to use its GraphQL schema.</p>
  {:else}
    <SubTabs label="GraphQL" items={TABS} value={tab} onchange={(t) => go({ tab: t })}>
      {#snippet end()}
        <label class="form-row"
          ><Icon name="branch" size={13} /> Branch
          <select
            class="select sm mono"
            aria-label="Branch"
            value={branch ?? MAIN}
            onchange={(e) => go({ branch: e.currentTarget.value })}
          >
            {#each branchNames as b (b)}<option value={b}>{b}</option>{/each}
          </select></label
        >
      {/snippet}
    </SubTabs>

    <div role="tabpanel" id="panel-{tab}" aria-labelledby="tab-{tab}" class="tabpanel">
      {#if tab !== 'config' && ctrl.schema.status === 'loading'}
        <p class="muted"><span class="spinner"></span> Reading the schema…</p>
      {:else if tab !== 'config' && ctrl.schema.status === 'error'}
        <div class="error-box" role="alert">
          {ctrl.schema.error}
          <button class="btn sm" onclick={() => ctrl.loadSchema()}>Retry</button>
        </div>
      {:else if tab !== 'config' && ctrl.schema.status === 'missing'}
        <div class="empty">
          <strong>No GraphQL schema is installed on {target}</strong>
          <p>
            A mapping schema names the classes and predicates that GraphQL types and fields read.
            Each branch has its own.
            {canAdmin
              ? 'The server can draft one from the SHACL shapes or the data.'
              : 'A dataset admin can install one.'}
          </p>
          {#if canAdmin}
            <button class="btn primary" onclick={() => go({ tab: 'config' })}
              >Set up a schema</button
            >
          {/if}
        </div>
      {:else if tab === 'playground'}
        <section class="panel" aria-label="Request">
          <div class="panel-head">
            {#if ctrl.running}
              <button class="btn sm" onclick={() => ctrl.stop()}
                ><Icon name="x" size={12} /> Stop</button
              >
            {:else}
              <button
                class="btn sm primary"
                disabled={!!denied || !!ctrl.problem}
                title={denied ?? ctrl.problem ?? formatShortcut(keymap['query.run'])}
                onclick={() => run()}
                ><Icon name="play" size={12} /> {mutation ? 'Run mutation' : 'Run'}</button
              >
            {/if}
            {#if mutation}
              <button
                class="btn sm"
                disabled={!!denied || !!ctrl.problem || ctrl.running}
                title={denied ?? 'Run it up to its commit and show what it would change'}
                onclick={(e) => (preview = { target, opener: e.currentTarget })}
                ><Icon name="eye" size={12} /> Preview changes</button
              >
            {/if}
            {#if ctrl.operations.length > 1}
              <label class="form-row small"
                >Operation
                <select
                  class="select sm mono"
                  value={ctrl.operationName ?? ''}
                  onchange={(e) => {
                    ctrl.operationName = e.currentTarget.value || null;
                    ctrl.persist();
                  }}
                >
                  <option value="">Choose…</option>
                  {#each ctrl.operations.filter((o) => o.name) as o (o.from)}
                    <option value={o.name}>{o.name} ({o.kind})</option>
                  {/each}
                </select></label
              >
            {/if}
            <span class="spacer"></span>
            <label
              class="form-row small"
              title={ctrl.fixedReasoning === null
                ? 'GraphQL reads stored inferences. It does not derive while it reads.'
                : 'The configuration fixes what every request reads.'}
              >Reasoning
              {#if ctrl.fixedReasoning === null}
                <select
                  class="select sm"
                  value={ctrl.reasoning}
                  onchange={(e) => (reasoningPref.mode = e.currentTarget.value as GraphqlReasoning)}
                >
                  <option value=""
                    >Dataset default{unavailable ? ` (no ${unavailable} here)` : ''}</option
                  >
                  <option value="false">Off</option>
                  <option value="materialized">Materialized</option>
                </select>
              {:else}
                <select class="select sm" disabled>
                  <option>{ctrl.fixedReasoning ? 'Materialized' : 'Off'} (configuration)</option>
                </select>
              {/if}
            </label>
            <label class="form-row small" title="Report the SPARQL queries the request runs as"
              ><input type="checkbox" bind:checked={ctrl.explain} /> Show SPARQL</label
            >
          </div>
          <div class="panel-body editors">
            <GraphqlEditor
              bind:this={editor}
              value={ctrl.query}
              onchange={(v) => {
                ctrl.query = v;
                ctrl.persist();
              }}
              label="GraphQL document"
              schema={ctrl.api}
              onrun={() => run()}
              height={320}
              hint={'query {\n  …\n}'}
            />
            <div class="variables">
              <GraphqlEditor
                value={ctrl.variables}
                onchange={(v) => {
                  ctrl.variables = v;
                  ctrl.persist();
                }}
                label="Variables as JSON"
                language="json"
                onrun={() => run()}
                height={320}
                hint={'Variables, such as {"id": "…"}'}
              />
            </div>
          </div>
          {#if denied || (ctrl.query.trim() && ctrl.problem)}
            <p class="panel-body warn-text small problem">{denied ?? ctrl.problem}</p>
          {/if}
        </section>
        {#if ctrl.failure}<div class="error-box" role="alert">{ctrl.failure}</div>{/if}
        {#if ctrl.running}
          <p class="muted" role="status"><span class="spinner"></span> Running…</p>
        {:else if ctrl.answer}
          <GraphqlResult
            answer={ctrl.answer}
            onlocate={(line, column) => {
              editor?.showError(line, column);
              editor?.focus();
            }}
          />
        {/if}
      {:else if tab === 'schema' && ctrl.schema.status === 'ready'}
        {#key ctrl.schema}
          <GraphqlSchemaBrowser
            sdl={ctrl.schema.sdl}
            schema={ctrl.schema.api}
            name={target}
            ontry={tryField}
          />
        {/key}
      {:else if tab === 'config'}
        <GraphqlConfigPanel ctrl={config} {canAdmin} onchanged={() => ctrl.loadSchema()} />
      {/if}
    </div>
  {/if}
</div>

{#if preview && preview.target === target && ds}
  {@const { opener } = preview}
  {#key preview}
    <ReviewedWrite
      ds={target}
      subject="GraphQL mutation"
      input={ctrl.input}
      problem={ctrl.problem ?? (mutation ? null : 'The operation is not a mutation.')}
      review={async (signal) => {
        await auth.ensure();
        return branchRevision(target, signal);
      }}
      read={(revision, extra) =>
        previewMutation(target, ctrl.request, revision, { ...extra, reasoning: ctrl.reads })}
      label="Commit mutation"
      oncommit={(revision) => {
        preview = null;
        void run(revision);
      }}
      {canWrite}
      prefixes={app.prefixes(ds)}
      {opener}
      onclose={() => (preview = null)}
    />
  {/key}
{/if}

<style>
  .tabpanel {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--gap);
    min-width: 0;
  }
  .panel-head {
    flex-wrap: wrap;
  }
  .editors {
    display: grid;
    grid-template-columns: minmax(0, 2fr) minmax(0, 1fr);
    gap: var(--sp-3);
  }
  .problem {
    padding-top: 0;
  }
  @media (max-width: 900px) {
    .editors {
      grid-template-columns: minmax(0, 1fr);
    }
    .variables :global(.editor) {
      height: 140px !important;
    }
  }
</style>
