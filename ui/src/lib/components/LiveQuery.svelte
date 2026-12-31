<script lang="ts">
  import { deploymentPath } from '$lib/deployment';
  import { onMount, onDestroy } from 'svelte';
  import { fade } from 'svelte/transition';
  import { errorMessage } from '$lib/api';
  import { LiveResults } from '$lib/live-results';
  import { toSparql } from '$lib/rdf';
  let { name, query }: { name: string; query: string } = $props();
  let socket = $state.raw<WebSocket>(),
    error = $state('');
  let answer = $state.raw<ReturnType<LiveResults['apply']>>(null);
  // Rows retained across a diff keep their object identity.
  let previous = $state.raw<Set<object>>();
  function stop() {
    const old = socket;
    socket = undefined;
    old?.close();
    answer = null;
  }
  function stream() {
    stop();
    error = '';
    const url = new URL(
      deploymentPath('/api/v1/datasets/' + encodeURIComponent(name) + '/live/ws'),
      location.href,
    );
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = (socket = new WebSocket(url));
    const live = new LiveResults();
    const text = query;
    ws.onopen = () => {
      if (socket === ws) ws.send(JSON.stringify({ id: 'preview', query: text }));
    };
    ws.onmessage = (e) => {
      if (socket !== ws) return;
      try {
        const frame = JSON.parse(e.data);
        if (frame.id === 'preview' || frame.event === 'error') {
          previous = frame.event === 'diff' ? new Set(answer?.sample) : undefined;
          answer = live.apply(frame);
        }
      } catch (e) {
        error = errorMessage(e);
        stop();
      }
    };
    ws.onclose = () => {
      if (socket === ws) {
        error = 'Live connection closed. Start again to refresh.';
        stop();
      }
    };
  }

  onMount(() => {
    try {
      stream();
    } catch (e) {
      error = errorMessage(e);
    }
  });
  onDestroy(stop);
</script>

{#if error}<p role="alert">{error}</p>{/if}
{#if answer}
  <p role="status">
    Live at commit {answer.commit} · {answer.value ??
      'Showing ' + answer.sample.length + ' of ' + answer.size + ' rows'}
  </p>
  {#if answer.value == null}
    <div class="preview">
      <table>
        <thead
          ><tr
            >{#each answer.vars as v}<th>{v}</th>{/each}<th>Count</th></tr
          ></thead
        >
        <tbody
          >{#each answer.sample as row, i (JSON.stringify( [row.position == null ? null : i, row.values, row.count] ))}<tr
              class:added={previous && !previous.has(row)}
              out:fade={{ duration: 180 }}
              >{#each row.values as t}<td>{t ? toSparql(t) : '—'}</td>{/each}<td
                >{row.count ?? 1}</td
              ></tr
            >{/each}</tbody
        >
      </table>
    </div>
  {/if}
{:else if socket}<p role="status">Receiving snapshot…</p>{/if}

<style>
  .preview {
    max-height: 20rem;
    overflow: auto;
  }
  td,
  th {
    text-align: left;
    padding: 4px 8px;
  }
  tr.added {
    animation: flash 1.1s ease-out;
  }
  @keyframes flash {
    from {
      background: var(--added-soft);
    }
    to {
      background: transparent;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    tr.added {
      animation: none;
    }
  }
</style>
