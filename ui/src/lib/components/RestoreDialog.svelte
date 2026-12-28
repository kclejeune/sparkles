<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { resolve } from '$app/paths';
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import { auth, endWithCaller } from '$lib/auth.svelte';
  import { datasetNameHint, validDatasetName } from '$lib/dataset-name';
  import * as b from '$lib/backups';
  import { defaultRestoreName, fmtCommitAge, restoreLoss } from '$lib/backups-format';
  import { fmtBytes, fmtInt, fmtTime } from '$lib/format';
  import { LatestRun } from '$lib/supersede';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import TaskRecovery from './TaskRecovery.svelte';
  import TaskProgress from './TaskProgress.svelte';

  let {
    backup = $bindable(null),
    choices = [],
    readOnly = false,
    onfinished,
  }: {
    /** The backup to restore (preselected); null closes the dialog. */
    backup?: b.BackupSummary | null;
    /** Other backups offered in the first step (the dataset's). */
    choices?: b.BackupSummary[];
    /** The server is read-only: restores are refused. */
    readOnly?: boolean;
    onfinished?: (t: api.Task) => void;
  } = $props();

  let chosen = $state<b.BackupSummary | null>(null);
  let mode = $state<'new' | 'replace'>('new');
  let target = $state('');
  let confirmText = $state('');
  let identity = $state<b.Identity>('auto');
  let check = $state<b.RestoreCheck>('quick');
  let keepReplaced = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let task = $state<api.Task | null>(null);
  let result = $state<api.Task | null>(null);
  // The request as submitted: the progress and completion views read this, not the form.
  let submitted = $state<{ backup: b.BackupSummary; replace: boolean; target: string } | null>(
    null,
  );

  $effect(() => {
    const bk = backup;
    if (bk) untrack(() => reset(bk));
  });

  /** A fresh dialog for `bk` (not rerun when the dataset list refreshes). */
  function reset(bk: b.BackupSummary) {
    chosen = bk;
    mode = 'new';
    // disaster recovery: a backup of a dataset this server lacks restores under its name
    const names = app.datasets.map((d) => d.name);
    target = names.includes(bk.dataset.name)
      ? defaultRestoreName(bk.dataset.name, names)
      : bk.dataset.name;
    confirmText = '';
    identity = 'auto';
    check = 'quick';
    keepReplaced = false;
    error = null;
    task = null;
    result = null;
    submitted = null;
    busy = false;
    runs.abortAll();
  }

  /** The request of the open dialog. One of an earlier dialog leaves this one alone. */
  const runs = new LatestRun();
  onDestroy(() => runs.abortAll());

  const cur = $derived(chosen ?? backup);
  // Closing here keeps no task: it belongs to the caller who may no longer see it.
  endWithCaller({
    open: () => backup != null,
    access: () => ({ ds: cur?.dataset.name ?? '', need: 'admin' }),
    end: () => (backup = null),
    revoke: () => {
      confirmText = '';
      keepReplaced = false;
    },
  });
  const allowed = $derived(!!cur && auth.holder(cur.dataset.name, 'admin') !== null);
  const options = $derived(
    cur && !choices.some((c) => c.name === cur.name && c.repository === cur.repository)
      ? [cur, ...choices]
      : choices,
  );
  const live = $derived(cur ? app.datasets.find((d) => d.name === cur.dataset.name) : undefined);
  // a replacement is confirmed for the dataset that had the name then, not for a later one
  let confirmedId: string | undefined;
  const confirmsLive = () => confirmText === live?.name && confirmedId === live?.id;
  const identified = $derived(JSON.stringify([live?.id, live?.type]));
  $effect(() => {
    void identified;
    untrack(() => {
      confirmText = '';
      keepReplaced = false;
    });
  });
  const sameLineage = $derived(!!cur && !!live && live.id === cur.dataset.id);
  const canReplace = $derived(!!live && live.type === 'persistent' && auth.can(live.name, 'admin'));
  const replaceWhy = $derived(
    !live
      ? `This server has no dataset named ${cur?.dataset.name}.`
      : live.type !== 'persistent'
        ? 'In-memory datasets cannot be replaced.'
        : !auth.can(live.name, 'admin')
          ? `You need admin access to ${live.name} to replace it.`
          : '',
  );
  const loss = $derived(cur && live ? restoreLoss(live.head, cur.commit.seq, sameLineage) : null);
  const finalTarget = $derived(mode === 'replace' ? (live?.name ?? '') : target);

  const targetTaken = $derived(app.datasets.some((d) => d.name === target));
  const targetOk = $derived(
    mode === 'replace'
      ? canReplace && confirmText === live?.name
      : validDatasetName(target) && !targetTaken,
  );

  // the identity rule, as the server applies it
  const idElsewhere = $derived(
    !!cur &&
      app.datasets.some(
        (d) => d.id === cur.dataset.id && !(mode === 'replace' && d.name === live?.name),
      ),
  );
  const replacesSource = $derived(mode === 'replace' && sameLineage);
  const autoKeeps = $derived(!idElsewhere && !replacesSource);
  const keepWhy = $derived(
    idElsewhere
      ? 'Another dataset on this server has this id.'
      : replacesSource && live?.head != null && cur && live.head > cur.commit.seq
        ? `${live.name} has commits after ${cur.commit.seq}. Keeping the id would reuse their commit numbers.`
        : '',
  );
  $effect(() => {
    if (keepWhy && identity === 'keep') identity = 'auto';
  });

  const identityText = $derived(
    identity === 'auto'
      ? `automatic, ${autoKeeps ? 'keeps the id' : 'a new id'}`
      : identity === 'new'
        ? 'a new id'
        : 'keeps the id',
  );
  const checkText = $derived(
    check === 'full' ? 'full check' : check === 'quick' ? 'quick check' : 'no check',
  );

  async function submit() {
    if (!cur || busy || readOnly || !targetOk) return;
    const owns = runs.claim('submit');
    const replace = mode === 'replace';
    const lease = auth.lease(
      cur.dataset.name,
      'admin',
      () => owns() && backup != null && (!replace || (canReplace && confirmsLive())),
    );
    if (!lease?.stands()) return;
    const sub = { backup: cur, replace, target: finalTarget };
    submitted = sub;
    busy = true;
    error = null;
    try {
      const started = await b.restoreBackup(
        ...b.pathOf(sub.backup),
        {
          target: sub.target,
          replace: sub.replace,
          identity,
          check,
          ...(sub.replace ? { keepReplaced } : {}),
        },
        lease.beforeSend,
      );
      if (owns()) task = started;
    } catch (e) {
      if (!owns()) return;
      error = api.errorMessage(e);
      submitted = null;
    } finally {
      if (owns()) busy = false;
    }
  }

  function finished(t: api.Task) {
    if (result) return;
    task = t;
    result = t;
    if (t.state === 'done') {
      toasts.push(
        'success',
        `Restored ${submitted?.backup.name} into /${t.target ?? submitted?.target}`,
      );
      void app.refreshDatasets();
    }
    onfinished?.(t);
  }

  const pick = (key: string) => {
    chosen = options.find((o) => `${o.repository}/${o.name}` === key) ?? chosen;
  };
  let recovery: TaskRecovery | undefined = $state();
  function dismiss() {
    if (busy) return;
    const pending = task;
    if (pending)
      recovery?.follow(`Restore ${submitted?.backup.name} into /${submitted?.target}`, pending);
    backup = null;
  }
</script>

<TaskRecovery
  bind:this={recovery}
  onfinish={(t) => {
    if (t.state === 'done') void app.refreshDatasets();
    onfinished?.(t);
  }}
/>

<Modal
  open={backup != null}
  title="Restore {cur?.dataset.name ?? ''}"
  width={600}
  closeDisabled={busy}
  onclose={dismiss}
>
  {#if cur}
    {#if !task || !submitted}
      <!-- locked while the request is pending, so the form cannot drift from what was sent -->
      <fieldset class="lock" disabled={busy}>
        {#if options.length > 1}
          <label class="field">
            Backup
            <select
              class="select"
              value="{cur.repository}/{cur.name}"
              onchange={(e) => pick(e.currentTarget.value)}
            >
              {#each options as o (`${o.repository}/${o.name}`)}
                <option value="{o.repository}/{o.name}"
                  >{o.name} · {o.repository} · commit {o.commit.seq}</option
                >
              {/each}
            </select>
          </label>
        {/if}
        <dl class="kv">
          <dt>Backup</dt>
          <dd>
            <span class="mono">{cur.name}</span> <span class="faint">in {cur.repository}</span>
          </dd>
          <dt>Dataset</dt>
          <dd>
            <span class="mono">{cur.dataset.name}</span>
            {#if live && !sameLineage}<span
                class="badge warn"
                title="The backup's dataset id differs from the live dataset's">other lineage</span
              >{:else if !live}<span class="faint">· not on this server</span>{/if}
          </dd>
          <dt>Commit</dt>
          <dd>
            {fmtCommitAge(cur.commit)}
            <span class="faint"
              >· {fmtInt(cur.commit.quads)} quads · {fmtBytes(cur.logicalBytes)} · completed {fmtTime(
                cur.completed,
              )}</span
            >
          </dd>
          {#if cur.note}
            <dt>Note</dt>
            <dd>{cur.note}</dd>
          {/if}
        </dl>
        {#if cur.verified?.status === 'error'}
          <p class="note bad">
            <Icon name="alert" size={13} /> Its last verification ({cur.verified.level}) found
            errors. The restore checks every blob and stops if one is damaged.
          </p>
        {/if}

        <fieldset>
          <legend>Restore into</legend>
          <div class="segmented" role="radiogroup" aria-label="Restore into">
            <label><input type="radio" bind:group={mode} value="new" />A new dataset</label>
            <label title={replaceWhy || undefined}
              ><input
                type="radio"
                bind:group={mode}
                value="replace"
                disabled={!canReplace}
              />Replace
              <span class="mono">{cur.dataset.name}</span></label
            >
          </div>
          <span class="hint"
            >{mode === 'replace'
              ? 'Requests to the dataset pause for a few seconds while it is replaced.'
              : canReplace
                ? 'Existing datasets are not touched.'
                : `Existing datasets are not touched. ${replaceWhy}`}</span
          >
        </fieldset>
        {#if mode === 'new'}
          <label class="field">
            Name
            <input
              class="input mono"
              bind:value={target}
              autocomplete="off"
              spellcheck="false"
              aria-invalid={!!target && !targetOk}
            />
            <span class="hint" class:bad={!!target && !targetOk}>
              {#if target && !validDatasetName(target)}{datasetNameHint}{:else if targetTaken}A
                dataset with this name already exists.{:else}Served at <span class="mono"
                  >/{target || 'name'}/sparql</span
                >{/if}
            </span>
          </label>
        {:else if live}
          <div class="compare">
            <div>
              <span class="faint small">Now</span>
              <strong>commit {live.head ?? '?'}</strong>
              <span class="faint small">{fmtInt(live.quads)} quads</span>
            </div>
            <Icon name="chevron" size={14} />
            <div>
              <span class="faint small">After the restore</span>
              <strong>commit {cur.commit.seq}</strong>
              <span class="faint small">{fmtInt(cur.commit.quads)} quads</span>
            </div>
          </div>
          {#if loss}
            <p class="note" class:bad={loss.lost > 0}>
              <Icon name={loss.lost > 0 ? 'alert' : 'info'} size={13} />
              {loss.text}.
            </p>
          {/if}
          <label class="field">
            <span>Type <span class="mono">{live.name}</span> to confirm</span>
            <input
              class="input mono"
              bind:value={
                () => confirmText,
                (typed) => {
                  confirmText = typed;
                  confirmedId = live?.id;
                }
              }
              placeholder={live.name}
              autocomplete="off"
              spellcheck="false"
            />
          </label>
          <label class="check">
            <input type="checkbox" bind:checked={keepReplaced} /> Keep the replaced copy
            <span class="faint"
              >(as <span class="mono">.replaced-{live.name}-…</span> in the data directory)</span
            >
          </label>
        {/if}

        <details class="disclosure">
          <summary
            >Dataset id and check <span class="faint">· {identityText} · {checkText}</span></summary
          >
          <div class="disclosure-body">
            <fieldset>
              <legend>Dataset id</legend>
              <div class="segmented" role="radiogroup" aria-label="Dataset id">
                <label><input type="radio" bind:group={identity} value="auto" />Automatic</label>
                <label><input type="radio" bind:group={identity} value="new" />New id</label>
                <label title={keepWhy || undefined}
                  ><input
                    type="radio"
                    bind:group={identity}
                    value="keep"
                    disabled={!!keepWhy}
                  />Keep the id</label
                >
              </div>
              <span class="hint"
                >{#if identity === 'auto'}Keeps the backup's id unless another dataset on this
                  server has it, such as the dataset it was taken from. This restore: <strong
                    >{autoKeeps ? 'keeps the id' : 'a new id'}</strong
                  >.{:else if identity === 'new'}Starts a new lineage that records the backup as its
                  fork point. Commit numbers continue after {cur.commit.seq}.{:else}For disaster
                  recovery. The restored dataset continues the same lineage.{/if}{#if keepWhy}
                  {keepWhy}{/if}</span
              >
            </fieldset>
            <fieldset>
              <legend>Check after restoring</legend>
              <div class="segmented" role="radiogroup" aria-label="Check after restoring">
                {#each [['quick', 'Quick'], ['full', 'Full'], ['none', 'Skip']] as [v, label] (v)}
                  <label><input type="radio" bind:group={check} value={v} />{label}</label>
                {/each}
              </div>
              <span class="hint"
                >{check === 'full'
                  ? 'Reads every index file. Slower, for storage you suspect is damaged.'
                  : check === 'quick'
                    ? 'Checks the structure and the commit catalog. Every blob is hashed either way.'
                    : 'Only the blob hashes and the head commit are checked.'}</span
              >
            </fieldset>
          </div>
        </details>
      </fieldset>
      {#if readOnly}<p class="note bad">The server is read-only, so it cannot restore.</p>{/if}
      {#if error}<div class="error-box">{error}</div>{/if}
    {:else}
      {@const sub = submitted}
      <p class="summary">
        Restoring <span class="mono">{sub.backup.name}</span> (commit {sub.backup.commit.seq}) {sub.replace
          ? 'in place of'
          : 'into'}
        <span class="mono">/{sub.target}</span>.
      </p>
      {#key task.id}
        <TaskProgress {task} onfinish={finished} />
      {/key}
      {#if result?.state === 'done'}
        <p class="done">
          <Icon name="check" size={14} />
          <span>/{result.target ?? sub.target} is ready.</span>
          <a
            class="btn sm"
            href={resolve('/datasets/[name]', { name: result.target ?? sub.target })}
            onclick={dismiss}>Open</a
          >
        </p>
      {/if}
    {/if}
  {/if}

  {#snippet actions()}
    {#if task}
      <button class="btn primary" onclick={dismiss}>Close</button>
    {:else}
      <button class="btn" disabled={busy} onclick={dismiss}>Cancel</button>
      <button
        class="btn primary"
        class:danger={mode === 'replace'}
        class:solid={mode === 'replace'}
        onclick={submit}
        disabled={busy || readOnly || !allowed || !targetOk}
      >
        {#if busy}<span class="spinner"></span>{/if}
        {mode === 'replace' ? `Replace ${live?.name}` : 'Restore'}
      </button>
    {/if}
  {/snippet}
</Modal>

<style>
  .kv {
    display: grid;
    grid-template-columns: 100px 1fr;
    gap: 6px 12px;
    margin: 0;
  }
  .kv dt {
    color: var(--text-2);
    font-size: var(--fs-sm);
  }
  .kv dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  /* groups the form only to disable it; adds no box of its own */
  fieldset.lock {
    display: contents;
  }
  fieldset {
    border: 0;
    padding: 0;
    margin: 0;
    display: grid;
    gap: 6px;
    min-width: 0;
  }
  details summary .faint {
    font-weight: 400;
  }
  legend {
    font-size: var(--fs-sm);
    color: var(--text-2);
    font-weight: 500;
    margin-bottom: 4px;
    padding: 0;
  }
  .check input {
    margin: 2px 0 0;
    accent-color: var(--iri);
  }
  .hint {
    font-weight: 400;
    color: var(--text-3);
    font-size: var(--fs-sm);
  }
  .hint.bad {
    color: var(--danger);
  }
  .check {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    font-size: var(--fs-sm);
  }
  .compare {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 10px 12px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
  }
  .compare div {
    display: grid;
  }
  .note {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0;
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  .note.bad {
    color: var(--danger);
  }
  .small {
    font-size: var(--fs-sm);
  }
  .summary {
    margin: 0;
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  .done {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 0;
    color: var(--ok);
  }
  .done span {
    color: var(--text);
  }
  a.btn {
    text-decoration: none;
  }
</style>
