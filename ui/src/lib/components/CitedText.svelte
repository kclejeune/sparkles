<script lang="ts">
  // The text of an answer whose cited sentences open their provenance chain. The markers stay
  // the caller's own controls, so each piece of text between them opens the same chain, and
  // only the first piece of a sentence is a tab stop.
  import type { Snippet } from 'svelte';
  import { answerSentences, plainSentence, type AnswerSentence } from '$lib/citations';

  let {
    text,
    citations,
    marker,
    ontrace,
  }: {
    text: string;
    citations: number[];
    /** Draws the `[n]` marker of these citations. */
    marker: Snippet<[{ text: string; rows: number[] }]>;
    /** A cited sentence was chosen. */
    ontrace: (sentence: string, cites: number[], opener: HTMLElement) => void;
  } = $props();

  const wordy = (s: string) => /[\p{L}\p{N}]/u.test(s);
  /** The answer's pieces: a marker, plain text, or a piece of a cited sentence. */
  const pieces = $derived(
    answerSentences(text, citations).flatMap((s) => {
      const lead = s.parts.findIndex((p) => !p.rows && wordy(p.text));
      return s.parts.map((p, j) => {
        const words = p.text.trimStart();
        return {
          ...p,
          sentence: s.cites.length && !p.rows && wordy(p.text) ? s : null,
          lead: j === lead,
          // the space between sentences is not part of the control
          space: p.text.slice(0, p.text.length - words.length),
          words,
        };
      });
    }),
  );

  function choose(s: AnswerSentence, e: Event) {
    ontrace(plainSentence(s), s.cites, e.currentTarget as HTMLElement);
  }
</script>

{#each pieces as p, i (i)}{#if p.rows}{@render marker({
      text: p.text,
      rows: p.rows,
    })}{:else if p.sentence}{p.space}<span
      class="sentence"
      role="button"
      tabindex={p.lead ? 0 : -1}
      aria-haspopup="dialog"
      title="Show where this sentence comes from"
      onclick={(e) => choose(p.sentence!, e)}
      onkeydown={(e) => {
        if (e.key !== 'Enter' && e.key !== ' ') return;
        e.preventDefault();
        choose(p.sentence!, e);
      }}>{p.words}</span
    >{:else}{p.text}{/if}{/each}

<style>
  .sentence {
    cursor: pointer;
    border-radius: var(--r-sm);
    text-decoration: underline dotted var(--border-strong);
    text-underline-offset: 3px;
  }
  .sentence:hover {
    background: var(--hover);
  }
  .sentence:focus-visible {
    outline: 2px solid var(--focus-ring);
  }
</style>
