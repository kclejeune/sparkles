<script lang="ts">
  // The state of a read as its receipt gives it (spec C35), and the receipt itself behind
  // the badge. A receipt that the page cannot use shows the reason in place of its facts.
  import {
    answeredRead,
    READ_STATE_LABELS,
    receiptFacts,
    receiptFileName,
    stateReason,
    type AnswerIdentity,
    type ReadScope,
  } from '$lib/read-receipt';
  import { toasts } from '$lib/app.svelte';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';

  let {
    value,
    scope,
    head = null,
    answer = {},
    open = $bindable(false),
  }: {
    /** The receipt as the server sent it. */
    value: unknown;
    /** What the page asked to read, so that another read's receipt cannot pass for it. */
    scope: ReadScope;
    /** The branch's newest known commit. */
    head?: number | null;
    /** What the answer says of itself outside the receipt, which has to agree with it. */
    answer?: AnswerIdentity;
    open?: boolean;
  } = $props();

  const read = $derived(answeredRead(value, scope, head, answer));
  const receipt = $derived('receipt' in read ? read.receipt : null);
  const label = $derived(READ_STATE_LABELS[read.state]);
  const reason = $derived('receipt' in read ? stateReason(read.state, read.receipt) : read.reason);
  const json = $derived(JSON.stringify(value, null, 2));

  async function copy() {
    try {
      await navigator.clipboard.writeText(json);
      toasts.push('success', 'Read receipt copied');
    } catch (e) {
      toasts.error('Could not copy the read receipt', e);
    }
  }

  function download() {
    const url = URL.createObjectURL(new Blob([json + '\n'], { type: 'application/json' }));
    const a = document.createElement('a');
    a.href = url;
    a.download = receipt ? receiptFileName(receipt) : 'read-receipt.json';
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
</script>

<button
  type="button"
  class="badge receipt"
  class:ok={read.state === 'ready'}
  class:warn={read.state !== 'ready'}
  data-testid="read-receipt"
  data-state={read.state}
  aria-haspopup="dialog"
  aria-label="Read receipt: {label}"
  title={reason}
  onclick={() => (open = true)}
  ><Icon name={read.state === 'ready' ? 'check' : 'alert'} size={11} /> {label}</button
>

<Modal bind:open title="Read receipt" width={560}>
  <p class="reason">
    <span class="badge" class:ok={read.state === 'ready'} class:warn={read.state !== 'ready'}
      >{label}</span
    >
    {reason}
  </p>
  {#if receipt}
    <dl>
      {#each receiptFacts(receipt) as fact (fact.label)}
        <dt>{fact.label}</dt>
        <dd>{fact.value}</dd>
      {/each}
    </dl>
  {/if}
  <details>
    <summary>Receipt as JSON</summary>
    <pre>{json}</pre>
  </details>
  {#snippet actions()}
    <button class="btn" onclick={copy}><Icon name="copy" size={13} /> Copy JSON</button>
    <button class="btn" onclick={download}
      ><Icon name="download" size={13} /> Download receipt</button
    >
  {/snippet}
</Modal>

<style>
  .receipt {
    border: 0;
    cursor: pointer;
    font-family: inherit;
  }
  .receipt:focus-visible {
    outline: 2px solid var(--iri);
    outline-offset: 1px;
  }
  .reason {
    margin: 0 0 var(--sp-3);
  }
  dl {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: var(--sp-1) var(--sp-3);
    margin: 0 0 var(--sp-3);
  }
  dt {
    color: var(--text-2);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  pre {
    max-height: 40vh;
    overflow: auto;
  }
</style>
