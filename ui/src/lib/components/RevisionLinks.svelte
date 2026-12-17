<script lang="ts">
  import { resolve } from '$app/paths';
  import { MAIN } from '$lib/branches';
  let { ds, branch, seq, graph }: { ds: string; branch: string; seq: number; graph?: string } =
    $props();
  const params = $derived(
    new URLSearchParams({
      ds,
      at: 'commit:' + seq,
      ...(branch === MAIN ? {} : { branch }),
      ...(graph ? { graph } : {}),
    }),
  );
</script>

<span class="links">
  <a
    href={resolve('/explore') + '?' + params}
    aria-label={'Explore ' + branch + ' at commit ' + seq}>Graph</a
  >
  <a
    href={resolve('/explore') + '?' + params + '&tab=schema'}
    aria-label={'Schema of ' + branch + ' at commit ' + seq}>Schema</a
  >
  <a href={resolve('/query') + '?' + params} aria-label={'Query ' + branch + ' at commit ' + seq}
    >Query</a
  >
</span>

<style>
  .links {
    display: inline-flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
    font-size: var(--fs-sm);
  }
</style>
