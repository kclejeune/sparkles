<script lang="ts">
  // Compact token-styled validation trace strip: focusNode → path → value ✗ constraint
  import type { Term } from '$lib/api';
  import { displayIri, displayTerm, type PrefixMap } from '$lib/rdf';

  let {
    focus,
    path = null,
    value = null,
    constraint = null,
    severity = 'violation',
    missingValue = false,
    prefixes,
  }: {
    focus: Term | string;
    path?: Term | { type: 'path'; value: string } | string | null;
    value?: Term | string | null;
    constraint?: string | null;
    severity?: 'violation' | 'warning' | 'info';
    missingValue?: boolean;
    prefixes: PrefixMap;
  } = $props();

  const focusText = $derived(
    typeof focus === 'string' ? displayIri(focus, prefixes) : displayTerm(focus, prefixes),
  );
  const pathText = $derived.by(() => {
    if (!path) return '';
    if (typeof path === 'string') return displayIri(path, prefixes);
    if (path.type === 'path') return path.value;
    return displayTerm(path, prefixes);
  });
  const valueText = $derived.by(() => {
    if (value) {
      return typeof value === 'string' ? value : displayTerm(value, prefixes);
    }
    return missingValue ? '(missing)' : '';
  });
  const mark = $derived(severity === 'warning' ? '⚠' : severity === 'info' ? '•' : '✗');
</script>

<div class="trace-strip mono" data-testid="validation-trace-strip" data-severity={severity}>
  <span class="chip focus">{focusText}</span>
  {#if pathText}
    <span class="arrow" aria-hidden="true">→</span>
    <span class="chip path">{pathText}</span>
  {/if}
  {#if valueText}
    <span class="arrow" aria-hidden="true">→</span>
    <span class="chip value" class:missing={!value && missingValue}>{valueText}</span>
  {/if}
  {#if constraint}
    <span class="chip constraint {severity}">{mark} {constraint}</span>
  {/if}
</div>

<style>
  .trace-strip {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-1);
    padding: var(--sp-1) var(--sp-2);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    background: var(--surface-2);
    font-size: var(--fs-xs);
    line-height: var(--lh-tight);
  }
  .chip {
    display: inline-flex;
    align-items: center;
    padding: var(--sp-half) var(--sp-1-5);
    border-radius: var(--r-sm);
    max-width: 100%;
    overflow-wrap: anywhere;
  }
  .focus {
    background: var(--surface);
    border: 1px solid var(--border);
    color: var(--iri);
    font-weight: 600;
  }
  .path {
    background: var(--surface-3);
    color: var(--text-2);
  }
  .value {
    background: var(--surface);
    border: 1px solid var(--border);
    color: var(--literal);
  }
  .value.missing {
    color: var(--text-3);
    border-style: dashed;
  }
  .arrow {
    color: var(--text-3);
    user-select: none;
  }
  .constraint {
    font-weight: 600;
  }
  .constraint.violation {
    background: var(--danger-soft);
    color: var(--danger);
  }
  .constraint.warning {
    background: var(--warn-soft);
    color: var(--warn);
  }
  .constraint.info {
    background: var(--inferred-soft);
    color: var(--inferred);
  }
</style>
