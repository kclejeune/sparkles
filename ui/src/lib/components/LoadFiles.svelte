<script lang="ts">
  import { fmtCount } from '$lib/format';
  import type { LoadFiles } from '$lib/upload';

  let { files }: { files: LoadFiles } = $props();
  const hidden = $derived(files.count - files.shown.length);
</script>

<div class="load-files">
  <p class="faint">{files.done} of {fmtCount(files.count, 'file')} parsed</p>
  <!-- Two files can have the same name, and the server keeps their order. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <ul aria-label="Files being loaded" tabindex="0">
    {#each files.shown as file, i (i)}
      <li class={file.state}>
        <span class="mono name" title={file.name}>{file.name}</span>
        <span class="mono detail" aria-hidden={file.state === 'parsing'}>{file.detail}</span>
        {#if file.state === 'parsing' || file.state === 'done'}
          <div
            class="bar"
            role="progressbar"
            aria-label="Progress of {file.name}"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={file.percent ?? undefined}
            aria-valuetext={file.detail}
          >
            <span style:width="{file.percent ?? 0}%"></span>
          </div>
        {/if}
      </li>
    {/each}
  </ul>
  {#if hidden > 0}<p class="faint">{fmtCount(hidden, 'more file')} not shown</p>{/if}
</div>

<style>
  .load-files {
    display: grid;
    gap: 4px;
    font-size: var(--fs-sm);
  }
  p {
    margin: 0;
  }
  ul {
    display: grid;
    gap: 6px;
    max-height: 240px;
    margin: 0;
    padding: 0;
    overflow-y: auto;
    list-style: none;
  }
  li {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    gap: 2px 12px;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .detail {
    color: var(--text-2);
  }
  .failed .detail {
    color: var(--danger);
  }
  .bar {
    grid-column: 1 / -1;
    height: 4px;
    border-radius: 2px;
    background: var(--surface-3);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--spark);
    transition: width 0.2s;
  }
  .done .bar span {
    background: var(--ok);
  }
</style>
