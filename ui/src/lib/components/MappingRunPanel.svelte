<script lang="ts">
  // The run form of the Mappings page: the files the mapping reads, the options, a dry run
  // with its changes and warnings, and then the run itself.
  import { fmtInt } from '$lib/format';
  import type { MappingRunState } from '$lib/mapping-run.svelte';
  import { previewText, runText } from '$lib/mappings';
  import DiffLines from './DiffLines.svelte';

  let {
    run,
    branch,
    allowed,
    unsaved = false,
  }: {
    run: MappingRunState;
    /** The name of the branch the run writes to. */
    branch: string;
    /** Whether the caller may write to the branch. */
    allowed: boolean;
    /** The editor holds changes that a run does not use. */
    unsaved?: boolean;
  } = $props();

  const m = $derived(run.mapping);
  const kept = $derived(run.preview?.changes);
</script>

{#if m}
  <section class="panel" aria-labelledby="mapping-run">
    <div class="panel-head"><h2 id="mapping-run">Run on {branch}</h2></div>
    <div class="panel-body body">
      {#if !allowed}
        <p class="muted">Running a mapping needs write access to {branch}.</p>
      {:else}
        {#if unsaved}
          <p class="muted" role="status">
            The run uses stored version {m.version.version} and leaves out the unsaved edits.
          </p>
        {/if}
        {#each run.required as name (`${m.name}/${name}`)}
          <label class="field"
            >File for {name}
            <input
              class="input"
              type="file"
              disabled={!!run.busy}
              onchange={(e) => run.setFile(name, e.currentTarget.files?.[0])}
            /></label
          >
        {/each}
        {#key m.name}
          <label class="field"
            >{run.required.length ? 'Other files, such as CSVW descriptions' : 'Files to map'}
            <input
              class="input"
              type="file"
              multiple
              disabled={!!run.busy}
              onchange={(e) => run.setExtra([...(e.currentTarget.files ?? [])])}
            /></label
          >
        {/key}
        <div class="options">
          <label class="field"
            >Write mode
            <select
              class="select"
              value={run.options.mode}
              disabled={!!run.busy}
              onchange={(e) => run.set({ mode: e.currentTarget.value as 'add' | 'replace' })}
            >
              <option value="add">Add the triples</option>
              <option value="replace">Replace the graphs it writes</option>
            </select></label
          >
          <label class="field"
            >Graph for every triple
            <input
              class="input"
              value={run.options.graph}
              disabled={!!run.busy}
              placeholder="as the mapping says"
              oninput={(e) => run.set({ graph: e.currentTarget.value })}
            /></label
          >
          <label class="field"
            >Base IRI
            <input
              class="input"
              value={run.options.base}
              disabled={!!run.busy}
              oninput={(e) => run.set({ base: e.currentTarget.value })}
            /></label
          >
          <label class="field"
            >Note for the commit
            <input
              class="input"
              value={run.options.note}
              disabled={!!run.busy}
              oninput={(e) => run.set({ note: e.currentTarget.value })}
            /></label
          >
        </div>
        {#if m.kind === 'template'}
          <label class="form-row"
            ><input
              type="checkbox"
              checked={run.options.lookup}
              disabled={!!run.busy}
              onchange={(e) => run.set({ lookup: e.currentTarget.checked })}
            /> Let the template read the dataset</label
          >
        {/if}
        {#if run.blocked}<p class="muted" data-testid="run-blocked">{run.blocked}</p>{/if}
        <div class="actions">
          <button
            class="btn"
            class:primary={!run.ready}
            disabled={!!run.blocked || !!run.busy}
            onclick={() => run.dryRun()}
            >{run.busy === 'preview' ? 'Previewing…' : 'Preview the run'}</button
          >
          <button
            class="btn"
            class:primary={run.ready}
            disabled={!run.ready}
            title={run.ready
              ? undefined
              : run.unverified
                ? 'The previewed commit is not confirmed'
                : 'Preview the run first'}
            onclick={() => run.run()}>{run.busy === 'run' ? 'Running…' : 'Run and commit'}</button
          >
        </div>
        {#if run.task}
          <p role="status">
            Task {run.task.id} is {run.task.state}{run.task.message
              ? `: ${run.task.message}`
              : ''}{run.task.progress == null
              ? '.'
              : `, ${Math.round(run.task.progress * 100)}% done.`}
            {#if run.task.cancellable !== false}
              <button class="btn sm" onclick={() => run.cancel()}>Cancel the run</button>
            {/if}
          </p>
        {/if}
        {#if run.error}<div class="error-box" role="alert">{run.error}</div>{/if}
        {#if run.preview}
          <div class="answer" data-testid="run-preview" role="status">
            <p>{previewText(run.preview)}</p>
            {#if run.unverified}
              <div class="error-box" role="alert" data-testid="run-unverified">
                The server did not confirm which commit of {branch} it previewed, so the run is held back.
                Preview the run again.
              </div>
            {/if}
            {#if run.preview.error}<div class="error-box">{run.preview.error}</div>{/if}
            {#if run.preview.validation?.total}
              <p class="muted">
                Write-time validation reported {fmtInt(run.preview.validation.total)}
                {run.preview.validation.total === 1 ? 'result' : 'results'}.
              </p>
            {/if}
          </div>
          {#if kept?.quads.length}
            <DiffLines
              quads={kept.quads}
              total={kept.total}
              label="Changes of the dry run"
              ds={run.target}
            />
            {#if kept.truncated}<p class="muted">
                The list shows the first {fmtInt(kept.quads.length)} of {fmtInt(kept.total)} changes.
              </p>{/if}
          {/if}
        {/if}
        {#if run.result}
          <div class="answer" data-testid="run-result" role="status">
            <p>{runText(run.result)}</p>
            {#if run.result.warnings.length}
              <ul>
                {#each run.result.warnings as w, i (i)}<li>{w}</li>{/each}
              </ul>
            {/if}
          </div>
        {/if}
      {/if}
    </div>
  </section>
{/if}

<style>
  .body {
    display: grid;
    gap: var(--sp-3);
  }
  .body p {
    margin: 0;
  }
  .options {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr));
    gap: var(--sp-3);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }
  .answer {
    display: grid;
    gap: var(--sp-2);
  }
</style>
