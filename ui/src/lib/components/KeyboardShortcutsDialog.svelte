<script lang="ts">
  // Global `?` Keyboard Shortcuts help dialog and Linear-style `G` navigation chords.
  // All entries are generated dynamically from `$lib/keymap` so the help sheet can never
  // drift from the live bindings.
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import { onMount } from 'svelte';
  import { app } from '$lib/app.svelte';
  import {
    createChordTracker,
    hasOpenModal,
    isMacPlatform,
    KEYMAP_REGISTRY,
    KEYMAP_SCOPE_LABELS,
    KEYMAP_SECTION_ORDER,
    matches,
    scopeForPath,
    type KeymapEntry,
    type KeymapScope,
    type KeymapSection,
  } from '$lib/keymap';
  import { isTypingTarget, launcher } from '$lib/launcher.svelte';
  import { navLink } from '$lib/shell';
  import { shortcutsSheet } from '$lib/shortcuts.svelte';
  import Icon from './Icon.svelte';
  import { Badge } from './ui/badge';
  import * as Dialog from './ui/dialog';
  import { Kbd } from './ui/kbd';
  import { Separator } from './ui/separator';

  let {
    mac = isMacPlatform(),
    chordTimeoutMs = 1000,
    pathname,
    onnavigate,
  }: {
    mac?: boolean;
    chordTimeoutMs?: number;
    pathname?: string;
    onnavigate?: (href: string) => void;
  } = $props();

  let filter = $state('');
  let selectedScope = $state<KeymapScope | 'all'>('all');

  const activePath = $derived(pathname ?? page.url.pathname);
  const activeScope = $derived(scopeForPath(activePath));

  const SCOPE_FILTERS: readonly { value: KeymapScope | 'all'; label: string }[] = [
    { value: 'all', label: 'All' },
    { value: 'global', label: KEYMAP_SCOPE_LABELS.global },
    { value: 'query', label: KEYMAP_SCOPE_LABELS.query },
    { value: 'explore', label: KEYMAP_SCOPE_LABELS.explore },
    { value: 'browse', label: KEYMAP_SCOPE_LABELS.browse },
    { value: 'ontology', label: KEYMAP_SCOPE_LABELS.ontology },
    { value: 'shapes', label: KEYMAP_SCOPE_LABELS.shapes },
    { value: 'thesaurus', label: KEYMAP_SCOPE_LABELS.thesaurus },
    { value: 'embedding', label: KEYMAP_SCOPE_LABELS.embedding },
  ];

  const SCOPE_SECTION: Partial<Record<KeymapScope, KeymapSection>> = {
    query: 'Query',
    explore: 'Explore',
    browse: 'Browse',
    ontology: 'Workbench',
    shapes: 'Workbench',
    thesaurus: 'Workbench',
    embedding: 'Embedding map',
  };

  function matchesFilter(entry: KeymapEntry, needle: string): boolean {
    if (!needle) return true;
    const hay = [
      entry.label,
      entry.description ?? '',
      entry.chord,
      entry.section,
      KEYMAP_SCOPE_LABELS[entry.scope],
      ...(entry.keywords ?? []),
    ]
      .join(' ')
      .toLowerCase();
    return needle.split(/\s+/).every((part) => hay.includes(part));
  }

  const grouped = $derived.by(() => {
    const needle = filter.trim().toLowerCase();
    const filtered = KEYMAP_REGISTRY.filter(
      (entry) =>
        (selectedScope === 'all' || entry.scope === selectedScope) && matchesFilter(entry, needle),
    );
    const bySection = new Map<KeymapSection, KeymapEntry[]>();
    for (const entry of filtered) {
      const list = bySection.get(entry.section) ?? [];
      list.push(entry);
      bySection.set(entry.section, list);
    }

    const currentSection = activeScope ? SCOPE_SECTION[activeScope] : undefined;
    const ordered = [...KEYMAP_SECTION_ORDER].sort((a, b) => {
      if (a === 'General') return -1;
      if (b === 'General') return 1;
      if (currentSection && a === currentSection) return -1;
      if (currentSection && b === currentSection) return 1;
      return KEYMAP_SECTION_ORDER.indexOf(a) - KEYMAP_SECTION_ORDER.indexOf(b);
    });

    return ordered
      .filter((section) => bySection.has(section))
      .map((section) => ({
        section,
        current: section === currentSection,
        items: bySection.get(section)!,
      }));
  });

  // Reset filter whenever the dialog closes so reopening starts fresh.
  $effect(() => {
    if (!shortcutsSheet.open) {
      filter = '';
      selectedScope = 'all';
    }
  });

  onMount(() => {
    const base = resolve('/').replace(/\/$/, '');
    const tracker = createChordTracker({
      timeoutMs: chordTimeoutMs,
      onChange: (prefix) => {
        shortcutsSheet.pendingChord = prefix;
      },
    });

    const navigateTo = (href: string) => {
      const full = navLink(base, href, app.current, page.url.searchParams);
      if (onnavigate) onnavigate(full);
      else void goto(full);
    };

    const seenPending = new WeakSet<KeyboardEvent>();

    // Intercept pending `G` chords in the capture phase so second keys (e.g. `G B` on the
    // embedding map) and `Escape` take precedence over document- or element-level page handlers.
    const onKeyDownCapture = (e: KeyboardEvent) => {
      if (!tracker.pending || e.defaultPrevented || e.isComposing) return;

      // Cancel any pending G chord immediately if focus entered a typing target, modal, or launcher.
      if (isTypingTarget(e.target) || launcher.open || hasOpenModal()) {
        tracker.cancel();
        return;
      }

      seenPending.add(e);

      // `?` opens the Keyboard Shortcuts help sheet and cancels the pending chord.
      if (matches(e, 'global.shortcuts')) {
        tracker.cancel();
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
        const active =
          document.activeElement instanceof HTMLElement ? document.activeElement : null;
        shortcutsSheet.show(active);
        return;
      }

      const result = tracker.handleKey(e);
      if (result.kind === 'cancelled') {
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
      } else if (result.kind === 'matched') {
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
        navigateTo(result.route.href);
      }
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (seenPending.has(e) || e.defaultPrevented || e.isComposing) return;

      // Cancel any pending G chord immediately if focus entered a typing target, modal, or launcher.
      if (isTypingTarget(e.target) || launcher.open || hasOpenModal()) {
        if (tracker.pending) tracker.cancel();
        return;
      }

      // `?` opens the Keyboard Shortcuts help sheet.
      if (matches(e, 'global.shortcuts')) {
        if (tracker.pending) tracker.cancel();
        e.preventDefault();
        const active =
          document.activeElement instanceof HTMLElement ? document.activeElement : null;
        shortcutsSheet.show(active);
        return;
      }

      const result = tracker.handleKey(e);
      if (result.kind === 'pending') {
        e.preventDefault();
      }
    };

    const onFocusIn = (e: FocusEvent) => {
      if (tracker.pending && isTypingTarget(e.target)) {
        tracker.cancel();
      }
    };

    const onBlur = () => {
      if (tracker.pending) tracker.cancel();
    };

    window.addEventListener('keydown', onKeyDownCapture, true);
    window.addEventListener('keydown', onKeyDown);
    document.addEventListener('focusin', onFocusIn, true);
    window.addEventListener('blur', onBlur);

    return () => {
      tracker.destroy();
      shortcutsSheet.pendingChord = null;
      window.removeEventListener('keydown', onKeyDownCapture, true);
      window.removeEventListener('keydown', onKeyDown);
      document.removeEventListener('focusin', onFocusIn, true);
      window.removeEventListener('blur', onBlur);
    };
  });

  function handleCloseAutoFocus(event: Event) {
    const target = shortcutsSheet.takeReturnTarget();
    if (target) {
      event.preventDefault();
      target.focus();
    }
  }
</script>

<Dialog.Root bind:open={shortcutsSheet.open}>
  <Dialog.Content
    data-testid="shortcuts-dialog"
    aria-label="Keyboard shortcuts"
    class="tw:max-w-[min(640px,calc(100vw-2*var(--sp-4)))] tw:gap-sp-3 tw:p-sp-4"
    onCloseAutoFocus={handleCloseAutoFocus}
  >
    <Dialog.Header class="tw:pr-sp-8">
      <Dialog.Title>Keyboard shortcuts</Dialog.Title>
      <Dialog.Description>
        Press <Kbd binding="global.shortcuts" {mac} size="xs" /> anywhere outside text fields to open
        this reference. Use <Kbd binding="global.palette" {mac} size="xs" /> for commands, entities, datasets,
        and saved queries.
      </Dialog.Description>
    </Dialog.Header>

    <div class="tw:grid tw:gap-sp-2">
      <label class="tw:relative tw:flex tw:items-center">
        <span class="tw:sr-only">Filter keyboard shortcuts</span>
        <span class="tw:pointer-events-none tw:absolute tw:left-sp-2-5 tw:text-faint">
          <Icon name="search" size={14} />
        </span>
        <input
          type="search"
          bind:value={filter}
          data-testid="shortcuts-filter"
          aria-label="Filter keyboard shortcuts"
          placeholder="Filter shortcuts by action, scope, or key…"
          autocomplete="off"
          spellcheck="false"
          class="tw:h-ctl tw:w-full tw:rounded-md tw:border tw:border-input tw:bg-surface tw:pr-sp-3 tw:pl-8 tw:text-base tw:text-foreground tw:placeholder:text-faint tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:outline-offset-1 tw:focus-visible:outline-ring"
        />
      </label>

      <div class="tw:flex tw:flex-wrap tw:gap-sp-1" role="group" aria-label="Filter by scope">
        {#each SCOPE_FILTERS as opt (opt.value)}
          {@const active = selectedScope === opt.value}
          <button
            type="button"
            aria-pressed={active}
            onclick={() => (selectedScope = opt.value)}
            class="tw:inline-flex tw:h-ctl-sm tw:cursor-pointer tw:items-center tw:gap-sp-1 tw:rounded-full tw:border tw:px-sp-2 tw:text-xs tw:font-medium tw:transition-colors tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-ring {active
              ? 'tw:border-border-strong tw:bg-surface-3 tw:text-foreground'
              : 'tw:border-border tw:bg-surface tw:text-muted-foreground tw:hover:bg-hover tw:hover:text-foreground'}"
          >
            {opt.label}
            {#if opt.value !== 'all' && opt.value === activeScope}
              <span class="tw:size-1.5 tw:rounded-full tw:bg-primary" aria-hidden="true"></span>
            {/if}
          </button>
        {/each}
      </div>
    </div>

    <div
      class="tw:grid tw:max-h-[min(52dvh,420px)] tw:gap-sp-4 tw:overflow-y-auto tw:pr-sp-1"
      data-testid="shortcuts-list"
    >
      {#each grouped as group (group.section)}
        <section aria-label={group.section} class="tw:grid tw:gap-sp-1-5">
          <div class="tw:flex tw:items-center tw:gap-sp-2">
            <h3
              class="tw:m-0 tw:text-xs tw:font-semibold tw:tracking-wide tw:text-faint tw:uppercase"
            >
              {group.section}
            </h3>
            {#if group.current}
              <Badge variant="spark">Current page</Badge>
            {/if}
          </div>
          <div
            class="tw:divide-y tw:divide-border/60 tw:rounded-md tw:border tw:border-border tw:bg-surface"
          >
            {#each group.items as entry (entry.id)}
              <div
                class="tw:flex tw:items-center tw:justify-between tw:gap-sp-3 tw:px-sp-3 tw:py-sp-2"
                data-shortcut-id={entry.id}
                data-shortcut-scope={entry.scope}
              >
                <div class="tw:min-w-0 tw:flex-1">
                  <div class="tw:flex tw:flex-wrap tw:items-center tw:gap-sp-1-5">
                    <span class="tw:text-base tw:font-medium tw:text-foreground">{entry.label}</span
                    >
                    {#if group.section === 'Workbench'}
                      <Badge variant="outline">{KEYMAP_SCOPE_LABELS[entry.scope]}</Badge>
                    {/if}
                  </div>
                  {#if entry.description}
                    <p class="tw:m-0 tw:mt-0.5 tw:text-xs tw:text-muted-foreground">
                      {entry.description}
                    </p>
                  {/if}
                </div>
                <Kbd binding={entry.id} {mac} size="sm" class="tw:shrink-0" />
              </div>
            {/each}
          </div>
        </section>
      {:else}
        <p class="tw:m-0 tw:py-sp-6 tw:text-center tw:text-sm tw:text-muted-foreground">
          No shortcuts match “{filter.trim()}”.
        </p>
      {/each}
    </div>

    <Separator />

    <div
      class="tw:flex tw:flex-wrap tw:items-center tw:justify-between tw:gap-sp-2 tw:text-xs tw:text-muted-foreground"
    >
      <span>
        In <Kbd binding="global.palette" {mac} size="xs" />: type <Kbd chord=">" size="xs" /> commands,
        <Kbd chord="@" size="xs" /> entities, <Kbd chord="#" size="xs" /> datasets,
        <Kbd chord="?" size="xs" /> saved queries.
      </span>
      <span><Kbd chord="Esc" size="xs" /> to close</span>
    </div>
  </Dialog.Content>
</Dialog.Root>

{#if shortcutsSheet.pendingChord}
  <div
    role="status"
    aria-live="polite"
    data-testid="chord-indicator"
    class="tw:fixed tw:right-sp-4 tw:bottom-sp-4 tw:z-50 tw:inline-flex tw:items-center tw:gap-sp-2 tw:rounded-md tw:border tw:border-border-strong tw:bg-popover tw:px-sp-3 tw:py-sp-2 tw:text-sm tw:text-popover-foreground tw:shadow-popover"
  >
    <Kbd chord={shortcutsSheet.pendingChord} {mac} size="sm" />
    <span>Go to… <span class="tw:text-faint">(Q, E, B, D, S, O, M…)</span></span>
    <span class="tw:text-xs tw:text-faint"><Kbd chord="Esc" size="xs" /> cancel</span>
  </div>
{/if}
