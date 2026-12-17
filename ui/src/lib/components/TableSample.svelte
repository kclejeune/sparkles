<script lang="ts">
  import { mappedSample, tableKind } from '$lib/upload';
  let { file, base, key, mapped }: { file: File; base: string; key: string; mapped: boolean } =
    $props();
  const limit = 65536;
  let sample = $state<string | null>(null);
  $effect(() => {
    const source = file;
    sample = null;
    if (mapped || !/\.(csv|tsv|tab)$/i.test(source.name)) return;
    let active = true;
    source
      .slice(0, limit)
      .text()
      .then(
        (text) => {
          if (active) sample = text;
        },
        () => {
          if (active) sample = '';
        },
      );
    return () => {
      active = false;
    };
  });
  const preview = $derived(
    sample
      ? mappedSample(
          sample,
          tableKind(file.name) === 'csv' ? ',' : '\t',
          base,
          key,
          file.size <= limit,
        )
      : null,
  );
</script>

{#if mapped}
  <p>The mapping or template determines the IRIs. Check its output before uploading.</p>
{:else if preview}
  <p>
    First row of {file.name} uses subject <code>{preview.subject}</code> and predicate
    <code>{preview.predicate}</code>.
  </p>
{:else if base.trim() && (sample !== null || !/\.(csv|tsv|tab)$/i.test(file.name))}
  <p>Cannot preview {file.name}. Check the key and the first row of the uncompressed table.</p>
{/if}

<style>
  p {
    overflow-wrap: anywhere;
  }
</style>
