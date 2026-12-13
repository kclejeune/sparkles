<script module lang="ts">
  export { mount } from 'svelte';
</script>

<script lang="ts">
  import Modal from '$components/Modal.svelte';
  import WhyDrawer, { type WhyDrawerTarget } from '$components/WhyDrawer.svelte';

  const ex = 'http://example.org/';
  const triple: WhyDrawerTarget = {
    kind: 'triple',
    triple: {
      s: { type: 'uri', value: ex + 'Subject' },
      p: { type: 'uri', value: ex + 'predicate' },
      o: { type: 'uri', value: ex + 'Object' },
    },
    past: true,
  };
  const classTarget: WhyDrawerTarget = {
    kind: 'class',
    classIri: ex + 'Class',
    title: 'Class proof',
    commit: 1,
  };
  const sameAs: WhyDrawerTarget = {
    kind: 'sameAs',
    subject: ex + 'Subject',
    object: ex + 'Object',
    cluster: [ex + 'Subject', ex + 'Object', ex + 'Another'],
    past: true,
  };
  let target = $state<WhyDrawerTarget | null>(null);
  let mounted = $state(true);
  let openerPresent = $state(true);
  let lower = $state(false);
  let lowerOpenerPresent = $state(true);
  let escapeCount = $state(0);

  function close() {
    target = null;
  }
</script>

<svelte:window
  onkeydown={(e) => {
    if (e.key === 'Escape') escapeCount++;
  }}
/>

<div tabindex="-1" data-testid="proof-workspace">
  {#if openerPresent}
    <button type="button" onclick={(e) => (target = { ...triple, opener: e.currentTarget })}>
      Open proof
    </button>
  {/if}
</div>
<button type="button" onclick={(e) => (target = { ...classTarget, opener: e.currentTarget })}>
  Open class proof
</button>
<button type="button" onclick={(e) => (target = { ...sameAs, opener: e.currentTarget })}>
  Open identity proof
</button>
<button type="button" onclick={() => (target = triple)}
  >Open proof without an explicit opener</button
>
<button type="button" onclick={() => (lower = true)}>Open lower dialog</button>
<output data-testid="ambient-escapes">{escapeCount}</output>

<Modal title="Lower dialog" bind:open={lower}>
  {#if lowerOpenerPresent}
    <div tabindex="-1" data-testid="lower-opener-wrapper">
      <button type="button" onclick={(e) => (target = { ...triple, opener: e.currentTarget })}>
        Open proof above lower dialog
      </button>
    </div>
  {/if}
</Modal>

{#if mounted}
  <WhyDrawer
    ds="uni"
    {target}
    prefixes={{ ex }}
    onclose={close}
    onopen={(iri) => {
      if (iri === ex + 'Object') {
        openerPresent = false;
        lowerOpenerPresent = false;
      } else mounted = false;
    }}
  />
{/if}
