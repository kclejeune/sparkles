<script lang="ts">
  // Status badge shared across the dataset index panels (full-text, spatial, vector).
  import Icon from './Icon.svelte';

  let {
    tone = 'off',
    label,
    title,
    icon,
  }: {
    tone?: 'ok' | 'warn' | 'danger' | 'off';
    label: string;
    title?: string;
    icon?: 'check' | 'alert' | null;
  } = $props();

  const resolvedIcon = $derived(
    icon !== undefined ? icon : tone === 'off' ? null : tone === 'ok' ? 'check' : 'alert',
  );
</script>

<span
  class="badge"
  class:ok={tone === 'ok'}
  class:warn={tone === 'warn'}
  class:danger={tone === 'danger'}
  {title}
>
  {#if resolvedIcon}<Icon name={resolvedIcon} size={12} />{/if}
  {label}
</span>

<style>
  .badge.warn {
    background: color-mix(in srgb, var(--warn) 14%, transparent);
    color: var(--warn);
  }
</style>
