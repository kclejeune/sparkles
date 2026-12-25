<script lang="ts">
  // The last run, the runs the branch's commits record and the stored versions of a mapping.
  import { fmtInt, fmtRelative } from '$lib/format';
  import { runText, type LastRun, type MappingVersion } from '$lib/mappings';
  import type { RunHistory } from '$lib/mappings-page.svelte';

  let {
    lastRun,
    history,
    versions,
    versionsError = null,
    current,
    branch,
    onmore,
    onrestore,
  }: {
    lastRun: LastRun | undefined;
    history: RunHistory;
    versions: readonly MappingVersion[];
    versionsError?: string | null;
    /** The stored version on the screen. */
    current: number;
    branch: string;
    onmore: () => void;
    /** Puts a version's text in the editor; absent for a caller who cannot save. */
    onrestore?: (version: number) => void;
  } = $props();
</script>

<section class="panel" aria-labelledby="mapping-runs">
  <div class="panel-head"><h2 id="mapping-runs">Run history</h2></div>
  <div class="panel-body body">
    {#if lastRun}
      <div data-testid="last-run">
        <p>
          The last run on any branch used version {lastRun.version} in {lastRun.mode} mode,
          {fmtRelative(lastRun.time)}{lastRun.author ? ` by ${lastRun.author}` : ''}.
          {runText(lastRun)}
          {lastRun.commit == null ? 'It changed nothing.' : `It made commit ${lastRun.commit}.`}
        </p>
        {#if lastRun.warnings?.length}
          <ul>
            {#each lastRun.warnings as w, i (i)}<li>{w}</li>{/each}
          </ul>
        {/if}
      </div>
    {:else}
      <p class="muted">This mapping has not run.</p>
    {/if}
    {#if history.error}<div class="error-box" role="alert">{history.error}</div>{/if}
    {#if history.runs.length}
      <div class="table-scroll">
        <table class="data">
          <thead
            ><tr><th>Commit</th><th>Version</th><th>Changes</th><th>Note</th><th>Time</th></tr
            ></thead
          >
          <tbody>
            {#each history.runs as r (r.commit.seq)}
              <tr>
                <td>{r.commit.seq}</td>
                <td>{r.version}</td>
                <td
                  >{r.commit.inserted == null
                    ? 'not shown'
                    : `+${fmtInt(r.commit.inserted)} −${fmtInt(r.commit.deleted ?? 0)}`}</td
                >
                <td>{r.note}</td>
                <td class="faint">{fmtRelative(r.commit.timestamp)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
    <p class="muted">
      {#if history.loading}
        Reading the commits of {branch}…
      {:else}
        {history.runs.length ? 'These runs are' : 'No run of this mapping is'} in the newest
        {fmtInt(history.scanned)} commits of {branch}. A run that changed nothing, or that another
        client gave its own commit message, is not listed.
      {/if}
    </p>
    {#if history.before != null}
      <div>
        <button class="btn sm" disabled={history.loading} onclick={onmore}
          >Scan older commits</button
        >
      </div>
    {/if}
  </div>
</section>

<section class="panel" aria-labelledby="mapping-versions">
  <div class="panel-head"><h2 id="mapping-versions">Versions</h2></div>
  <div class="panel-body">
    {#if versionsError}<div class="error-box" role="alert">{versionsError}</div>{/if}
    <ul class="versions">
      {#each versions as v (v.version)}
        <li>
          <strong>Version {v.version}</strong>
          {#if v.version === current}<span class="badge">current</span>{/if}
          <span>{v.message ?? ''}</span>
          <span class="faint">{v.author ? `${v.author}, ` : ''}{fmtRelative(v.created)}</span>
          {#if onrestore && v.version !== current}
            <button class="btn sm" onclick={() => onrestore(v.version)}
              >Open version {v.version} in the editor</button
            >
          {/if}
        </li>
      {/each}
    </ul>
  </div>
</section>

<style>
  .body {
    display: grid;
    gap: var(--sp-3);
  }
  .body p {
    margin: 0;
  }
  .versions {
    display: grid;
    gap: var(--sp-2);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .versions li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-1) var(--sp-2);
  }
</style>
