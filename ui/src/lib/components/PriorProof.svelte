<script lang="ts">
  // Why a previewed write's target entails a triple at the commit the preview read, under
  // the program that compared the inferences.
  import * as api from '$lib/api';
  import { explanationProgram, type ProgramMatch } from '$lib/explanation-program';
  import type { PrefixMap } from '$lib/rdf';
  import type { WhyTriple } from '$lib/why';
  import WhyPanel from './WhyPanel.svelte';

  let {
    ds,
    triple,
    commit,
    profile,
    prefixes,
  }: {
    ds: string;
    triple: WhyTriple;
    commit: number;
    /** The comparison's profile, or '' for the recorded program. */
    profile: string;
    prefixes: PrefixMap;
  } = $props();

  let program = $state.raw<ProgramMatch | null>(null);
  $effect(() => {
    const ctl = new AbortController();
    program = null;
    explanationProgram(ds, profile, ctl.signal).then(
      (p) => {
        if (!ctl.signal.aborted) program = p;
      },
      (e) => {
        if (!ctl.signal.aborted) program = { ok: false, message: api.errorMessage(e) };
      },
    );
    return () => ctl.abort();
  });
  const context = $derived(
    program?.ok ? ({ source: 'demand', profile: program.profile } as const) : null,
  );
</script>

{#if context}
  <WhyPanel {ds} {triple} {context} {prefixes} atCommit={commit} embedded />
{:else if program && !program.ok}
  <p class="error-box" role="status">{program.message}</p>
{:else}
  <p class="faint" role="status"><span class="spinner"></span> Reading the rule program…</p>
{/if}
