<script lang="ts" module>
  /** Truncate a long IRI in the middle, keeping the scheme/authority and local tail readable. */
  export function middleTruncateIri(iri: string, maxLen = 48): string {
    if (iri.length <= maxLen) return iri;
    const hash = iri.lastIndexOf('#');
    const slash = iri.lastIndexOf('/');
    const sep = Math.max(hash, slash);
    const tail = sep > 0 ? iri.slice(sep) : '';
    if (tail && tail.length < maxLen - 12) {
      const headLen = Math.max(10, maxLen - tail.length - 1);
      return `${iri.slice(0, headLen)}…${tail}`;
    }
    const keepHead = Math.ceil((maxLen - 1) * 0.55);
    const keepTail = Math.max(8, maxLen - 1 - keepHead);
    return `${iri.slice(0, keepHead)}…${iri.slice(-keepTail)}`;
  }

  const BENIGN_COEDIT_UNAVAILABLE = /^live co-editing unavailable for this ontology\.?$/i;

  /**
   * Show co-editing status when live co-editing is active or has failed;
   * hide only the routine baseline "Live co-editing unavailable for this ontology." state (P1-6).
   */
  export function shouldShowCoeditStatus(status: string | null | undefined): boolean {
    if (!status) return false;
    const trimmed = status.trim();
    if (!trimmed) return false;
    if (BENIGN_COEDIT_UNAVAILABLE.test(trimmed)) return false;
    return true;
  }
</script>

<script lang="ts">
  import type { Snippet } from 'svelte';
  import { KIND_SINGULAR, type EntityKind } from '$lib/ontology';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import { Badge } from '$components/ui/badge';
  import { Button } from '$components/ui/button';
  import * as DropdownMenu from '$components/ui/dropdown-menu';
  import * as Tooltip from '$components/ui/tooltip';
  import Icon from './Icon.svelte';

  let {
    iri,
    label,
    prefixes = {},
    kinds = [],
    readonly = false,
    browseHref,
    coeditStatus = null,
    onrename,
    ondelete,
    oncopy,
    presence,
    extraActions,
  }: {
    iri: string;
    label: string;
    prefixes?: PrefixMap;
    kinds?: readonly EntityKind[];
    readonly?: boolean;
    browseHref?: string;
    coeditStatus?: string | null;
    onrename?: (iri: string) => void;
    ondelete?: (iri: string) => void;
    oncopy?: (iri: string) => void;
    presence?: Snippet;
    extraActions?: Snippet;
  } = $props();

  const prefixed = $derived(displayIri(iri, prefixes));
  const shownIri = $derived(prefixed !== iri ? prefixed : middleTruncateIri(iri));
  const showStatus = $derived(shouldShowCoeditStatus(coeditStatus));
  const statusFailed = $derived(
    showStatus &&
      /\b(failed|denied|stopped|error|lost|offline|disconnect)/i.test(coeditStatus ?? ''),
  );
  const canRename = $derived(!readonly && !!onrename);
  const canDelete = $derived(!readonly && !!ondelete);
  const hasMoreMenu = $derived(canDelete || !!browseHref || !!oncopy);

  async function handleCopy() {
    if (oncopy) {
      oncopy(iri);
      return;
    }
    try {
      await navigator.clipboard.writeText(iri);
    } catch {
      // Clipboard may be unavailable in non-secure contexts.
    }
  }
</script>

<div
  class="entity-head tw:flex tw:flex-col tw:gap-sp-1-5 tw:border-b tw:border-border tw:bg-surface tw:px-sp-4 tw:py-sp-2-5"
  data-testid="onto-frame-header"
>
  <!-- Row 1: Entity label, kind badges, co-editing presence/status, Rename + More menu -->
  <div class="tw:flex tw:min-w-0 tw:flex-wrap tw:items-center tw:justify-between tw:gap-sp-2">
    <div class="tw:flex tw:min-w-0 tw:flex-1 tw:flex-wrap tw:items-center tw:gap-sp-1-5">
      <h2
        class="tw:m-0 tw:truncate tw:text-lg tw:font-semibold tw:leading-tight tw:text-foreground"
      >
        {label}
      </h2>
      {#if kinds.length}
        <span class="kinds tw:inline-flex tw:flex-wrap tw:items-center tw:gap-sp-1">
          {#each kinds as k (k)}
            <Badge variant="outline">{KIND_SINGULAR[k]}</Badge>
          {/each}
        </span>
      {/if}
    </div>

    <div class="tw:flex tw:shrink-0 tw:flex-wrap tw:items-center tw:gap-sp-1-5">
      {@render presence?.()}
      {#if showStatus}
        <span
          class="tw:text-xs tw:leading-none {statusFailed
            ? 'tw:text-danger'
            : 'tw:text-muted-foreground'}"
          role="status"
          data-coedit-status
        >
          {coeditStatus}
        </span>
      {/if}
      {@render extraActions?.()}
      {#if canRename}
        <Button
          variant="secondary"
          size="sm"
          onclick={() => onrename?.(iri)}
          data-testid="onto-rename-btn"
        >
          <Icon name="pencil" size={13} />
          Rename
        </Button>
      {/if}
      {#if hasMoreMenu}
        <DropdownMenu.Root>
          <DropdownMenu.Trigger>
            {#snippet child({ props })}
              <Button
                {...props}
                variant="secondary"
                size="sm"
                aria-label="More entity actions"
                data-testid="onto-more-trigger"
              >
                <Icon name="more" size={14} />
                More
              </Button>
            {/snippet}
          </DropdownMenu.Trigger>
          <DropdownMenu.Content align="end" data-testid="onto-more-menu">
            {#if browseHref}
              <DropdownMenu.Item class="tw:no-underline">
                {#snippet child({ props })}
                  <a {...props} href={browseHref}>
                    <Icon name="book" size={13} />
                    Open page in Browse
                  </a>
                {/snippet}
              </DropdownMenu.Item>
            {/if}
            <DropdownMenu.Item onSelect={() => void handleCopy()}>
              <Icon name="copy" size={13} />
              Copy full IRI
            </DropdownMenu.Item>
            {#if canDelete}
              <DropdownMenu.Separator />
              <DropdownMenu.Item
                variant="destructive"
                data-testid="onto-delete-item"
                onSelect={() => ondelete?.(iri)}
              >
                <Icon name="trash" size={13} />
                Delete
              </DropdownMenu.Item>
            {/if}
          </DropdownMenu.Content>
        </DropdownMenu.Root>
      {/if}
    </div>
  </div>

  <!-- Row 2: Prefixed name (or middle-truncated IRI) + Copy button, full IRI on hover/focus -->
  <div class="iri-row tw:flex tw:min-w-0 tw:items-center tw:gap-sp-1">
    <Tooltip.Provider delayDuration={150}>
      <Tooltip.Root>
        <Tooltip.Trigger>
          {#snippet child({ props })}
            <button
              {...props}
              type="button"
              class="iri mono tw:inline-block tw:max-w-full tw:cursor-pointer tw:truncate tw:whitespace-nowrap tw:rounded-sm tw:border-0 tw:bg-transparent tw:p-0 tw:text-left tw:text-xs tw:text-muted-foreground tw:hover:text-foreground tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:outline-ring"
              title={iri}
              data-full-iri={iri}
              data-testid="onto-frame-iri"
              onclick={() => void handleCopy()}
            >
              {shownIri}
            </button>
          {/snippet}
        </Tooltip.Trigger>
        <Tooltip.Content side="bottom" align="start" class="mono tw:max-w-md tw:break-all">
          {iri}
        </Tooltip.Content>
      </Tooltip.Root>
    </Tooltip.Provider>
    <Button
      variant="ghost"
      size="icon-sm"
      aria-label="Copy IRI"
      title="Copy entity IRI"
      onclick={() => void handleCopy()}
      data-testid="onto-copy-iri-btn"
    >
      <Icon name="copy" size={12} />
    </Button>
  </div>
</div>
