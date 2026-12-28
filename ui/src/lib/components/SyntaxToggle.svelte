<script lang="ts">
  // How the facts of a proof are written: in words, in Manchester syntax or as raw RDF.
  import { SYNTAXES, type ProofSyntax } from '$lib/proof-text';

  let { value = $bindable() }: { value: ProofSyntax } = $props();
  const name = $props.id();
</script>

<div class="segmented" role="radiogroup" aria-label="Proof syntax">
  {#each SYNTAXES as s (s.value)}
    <label><input type="radio" {name} value={s.value} bind:group={value} />{s.label}</label>
  {/each}
</div>
