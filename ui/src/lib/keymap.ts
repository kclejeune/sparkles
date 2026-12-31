// Unified scoped keyboard shortcut registry for Sparkles UI.
//
// Every global and scoped shortcut lives here so the keyboard handlers, tooltips,
// aria-keyshortcuts attributes, command palette hints, and the `?` Keyboard Shortcuts
// dialog stay in lockstep with zero overlapping conflicts.

export const keymap = {
  // Global shortcuts
  'global.palette': 'Mod+K',
  'global.shortcuts': '?',
  'search.page': '/',
  'ask.open': 'Shift+A',

  // Linear-style G navigation chords
  'nav.query': 'G Q',
  'nav.explore': 'G E',
  'nav.browse': 'G B',
  'nav.datasets': 'G D',
  'nav.sources': 'G S',
  'nav.ontology': 'G O',
  'nav.thesaurus': 'G T',
  'nav.shapes': 'G H',
  'nav.memory': 'G M',
  'nav.ask': 'G A',

  // Query workspace (and GraphQL playground run)
  'query.run': 'Mod+Enter',
  'query.format': 'Shift+Alt+F',
  'query.pattern': 'Alt+P',
  'query.history': 'H',
  'query.paths': 'Shift+P',
  'query.undo': 'Mod+Z',
  'query.redo': 'Mod+Shift+Z',
  'query.redoAlt': 'Mod+Y',
  'query.patternNode': 'N',
  'query.patternEdge': 'Shift+E',
  'query.patternOptional': 'O',
  'query.patternFilter': 'F',
  'query.patternTime': 'T',
  'query.patternJoin': 'J',

  // Explore workspace
  'explore.map': 'Shift+M',
  'explore.filters': 'Shift+G',
  'explore.facets': 'Shift+F',
  'explore.paths': 'Shift+P',
  'explore.why': 'W',
  'explore.history': 'H',
  'explore.graphHistory': 'Shift+H',
  'explore.overviewList': 'Shift+O',
  'validation.open': 'V',
  'validation.next': 'Shift+V',
  'lens.menu': 'Shift+L',
  'lens.size': 'Shift+1',
  'lens.colour': 'Shift+2',
  'lens.badge': 'Shift+3',
  'lens.edge': 'Shift+4',

  // Browse workspace
  'browse.edit': 'E',
  'browse.save': 'Mod+S',
  'browse.synonym': 'S',
  'browse.parent': 'P',
  'browse.axiom': 'A',
  'browse.undo': 'Mod+Z',
  'browse.redo': 'Mod+Shift+Z',

  // Workbench editors (Ontology, SHACL shapes, Thesaurus)
  'ontology.undo': 'Mod+Z',
  'ontology.redo': 'Mod+Shift+Z',
  'shapes.undo': 'Mod+Z',
  'shapes.redo': 'Mod+Shift+Z',
  'thesaurus.undo': 'Mod+Z',
  'thesaurus.redo': 'Mod+Shift+Z',

  // Embedding map
  'embedding.lasso': 'L',
  'embedding.box': 'B',
  'embedding.leiden': 'Shift+C',
} as const;

export type Binding = keyof typeof keymap;

export type KeymapScope =
  | 'global'
  | 'query'
  | 'explore'
  | 'ontology'
  | 'shapes'
  | 'thesaurus'
  | 'browse'
  | 'embedding';

export type KeymapSection =
  | 'General'
  | 'Navigation'
  | 'Query'
  | 'Explore'
  | 'Browse'
  | 'Workbench'
  | 'Embedding map';

export const KEYMAP_SCOPE_LABELS: Record<KeymapScope, string> = {
  global: 'Global',
  query: 'Query',
  explore: 'Explore',
  ontology: 'Ontology',
  shapes: 'SHACL shapes',
  thesaurus: 'Thesaurus',
  browse: 'Browse',
  embedding: 'Embedding map',
};

export const KEYMAP_SECTION_ORDER: readonly KeymapSection[] = [
  'General',
  'Navigation',
  'Query',
  'Explore',
  'Browse',
  'Workbench',
  'Embedding map',
];

export interface KeymapEntry {
  readonly id: Binding;
  readonly chord: (typeof keymap)[Binding];
  readonly scope: KeymapScope;
  readonly section: KeymapSection;
  readonly label: string;
  readonly description?: string;
  readonly keywords?: readonly string[];
}

type KeymapMeta = Omit<KeymapEntry, 'id' | 'chord'>;

export const KEYMAP_META: Record<Binding, KeymapMeta> = {
  'global.palette': {
    scope: 'global',
    section: 'General',
    label: 'Open command palette & search',
    description: 'Search pages, datasets, entities, saved queries (?), and commands (>)',
    keywords: ['launcher', 'search', 'commands', 'saved queries'],
  },
  'global.shortcuts': {
    scope: 'global',
    section: 'General',
    label: 'Show keyboard shortcuts',
    description: 'Open this keyboard shortcuts reference',
    keywords: ['help', 'hotkeys', 'keys', 'bindings'],
  },
  'search.page': {
    scope: 'global',
    section: 'General',
    label: 'Focus page search',
    description: 'Focus the current page search field, or open the launcher',
    keywords: ['find', 'filter'],
  },
  'ask.open': {
    scope: 'global',
    section: 'General',
    label: 'Open Ask assistant',
    description: 'Open or focus the Ask drawer for the current dataset',
    keywords: ['assistant', 'question', 'ai'],
  },

  'nav.query': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to Query',
    keywords: ['sparql', 'editor'],
  },
  'nav.explore': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to Explore',
    keywords: ['graph', 'schema'],
  },
  'nav.browse': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to Browse',
    keywords: ['ontology browser', 'terms'],
  },
  'nav.datasets': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to Datasets',
    keywords: ['catalog', 'manage'],
  },
  'nav.sources': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to Sources',
    keywords: ['catalog', 'mirrors', 'provenance'],
  },
  'nav.ontology': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to Ontology workbench',
    keywords: ['owl', 'classes', 'workbench'],
  },
  'nav.thesaurus': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to Thesaurus workbench',
    keywords: ['skos', 'concepts', 'workbench'],
  },
  'nav.shapes': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to SHACL shapes workbench',
    keywords: ['validation', 'shacl', 'workbench'],
  },
  'nav.memory': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to Memory',
    keywords: ['inbox', 'review'],
  },
  'nav.ask': {
    scope: 'global',
    section: 'Navigation',
    label: 'Go to Ask page',
    keywords: ['threads', 'questions'],
  },

  'query.run': {
    scope: 'query',
    section: 'Query',
    label: 'Run query or update',
    description: 'Execute the active SPARQL query, update, or GraphQL request',
    keywords: ['execute', 'graphql', 'submit'],
  },
  'query.format': {
    scope: 'query',
    section: 'Query',
    label: 'Format query',
    description: 'Pretty-print the active SPARQL query',
    keywords: ['indent', 'tidy', 'pretty'],
  },
  'query.pattern': {
    scope: 'query',
    section: 'Query',
    label: 'Toggle visual pattern pane',
    keywords: ['visual query', 'builder'],
  },
  'query.history': {
    scope: 'query',
    section: 'Query',
    label: 'Toggle query history',
    keywords: ['time slider', 'commits'],
  },
  'query.paths': {
    scope: 'query',
    section: 'Query',
    label: 'Find paths in result graph',
    keywords: ['shortest path', 'routes'],
  },
  'query.undo': {
    scope: 'query',
    section: 'Query',
    label: 'Undo in pattern pane',
    keywords: ['revert'],
  },
  'query.redo': {
    scope: 'query',
    section: 'Query',
    label: 'Redo in pattern pane',
  },
  'query.redoAlt': {
    scope: 'query',
    section: 'Query',
    label: 'Redo in pattern pane (alternate)',
  },
  'query.patternNode': {
    scope: 'query',
    section: 'Query',
    label: 'Add node in pattern pane',
    keywords: ['visual query', 'variable'],
  },
  'query.patternEdge': {
    scope: 'query',
    section: 'Query',
    label: 'Add edge in pattern pane',
    keywords: ['visual query', 'triple', 'predicate'],
  },
  'query.patternOptional': {
    scope: 'query',
    section: 'Query',
    label: 'Toggle OPTIONAL on focused edge',
    keywords: ['pattern'],
  },
  'query.patternFilter': {
    scope: 'query',
    section: 'Query',
    label: 'Add filter on focused variable',
    keywords: ['pattern'],
  },
  'query.patternTime': {
    scope: 'query',
    section: 'Query',
    label: 'Toggle operator time vs rows',
    keywords: ['plan', 'profile'],
  },
  'query.patternJoin': {
    scope: 'query',
    section: 'Query',
    label: 'Cycle join badges in plan overlay',
    keywords: ['plan', 'joins'],
  },

  'explore.map': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle graph map',
    keywords: ['geo', 'arcs'],
  },
  'explore.filters': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle graph filters',
    keywords: ['edges', 'classes'],
  },
  'explore.facets': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle graph facets',
    keywords: ['histograms', 'brush'],
  },
  'explore.paths': {
    scope: 'explore',
    section: 'Explore',
    label: 'Find paths between entities',
    keywords: ['routes'],
  },
  'explore.why': {
    scope: 'explore',
    section: 'Explore',
    label: 'Explain inferred edge',
    keywords: ['derivation', 'reasoning', 'proof'],
  },
  'explore.history': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle resource history',
    keywords: ['commits'],
  },
  'explore.graphHistory': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle graph & overview history',
    keywords: ['time slider', 'commits'],
  },
  'explore.overviewList': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle overview list view',
    keywords: ['accessible', 'table'],
  },
  'validation.open': {
    scope: 'explore',
    section: 'Explore',
    label: 'Open validation overlay',
    keywords: ['shacl', 'violations'],
  },
  'validation.next': {
    scope: 'explore',
    section: 'Explore',
    label: 'Next validation violation',
    keywords: ['shacl'],
  },
  'lens.menu': {
    scope: 'explore',
    section: 'Explore',
    label: 'Open canvas lenses menu',
    keywords: ['size', 'colour', 'badge', 'edge'],
  },
  'lens.size': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle size lens',
  },
  'lens.colour': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle colour lens',
  },
  'lens.badge': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle badge lens',
  },
  'lens.edge': {
    scope: 'explore',
    section: 'Explore',
    label: 'Toggle edge lens',
  },

  'browse.edit': {
    scope: 'browse',
    section: 'Browse',
    label: 'Enter edit mode',
    keywords: ['modify', 'curate'],
  },
  'browse.save': {
    scope: 'browse',
    section: 'Browse',
    label: 'Preview & save edits',
    keywords: ['commit'],
  },
  'browse.synonym': {
    scope: 'browse',
    section: 'Browse',
    label: 'Add synonym',
    keywords: ['altLabel', 'label'],
  },
  'browse.parent': {
    scope: 'browse',
    section: 'Browse',
    label: 'Add parent',
    keywords: ['subClassOf', 'broader'],
  },
  'browse.axiom': {
    scope: 'browse',
    section: 'Browse',
    label: 'Add axiom',
    keywords: ['owl'],
  },
  'browse.undo': {
    scope: 'browse',
    section: 'Browse',
    label: 'Undo last edit',
  },
  'browse.redo': {
    scope: 'browse',
    section: 'Browse',
    label: 'Redo undone edit',
  },

  'ontology.undo': {
    scope: 'ontology',
    section: 'Workbench',
    label: 'Undo ontology edit',
  },
  'ontology.redo': {
    scope: 'ontology',
    section: 'Workbench',
    label: 'Redo ontology edit',
  },
  'shapes.undo': {
    scope: 'shapes',
    section: 'Workbench',
    label: 'Undo SHACL shapes edit',
  },
  'shapes.redo': {
    scope: 'shapes',
    section: 'Workbench',
    label: 'Redo SHACL shapes edit',
  },
  'thesaurus.undo': {
    scope: 'thesaurus',
    section: 'Workbench',
    label: 'Undo thesaurus edit',
  },
  'thesaurus.redo': {
    scope: 'thesaurus',
    section: 'Workbench',
    label: 'Redo thesaurus edit',
  },

  'embedding.lasso': {
    scope: 'embedding',
    section: 'Embedding map',
    label: 'Toggle lasso selection',
  },
  'embedding.box': {
    scope: 'embedding',
    section: 'Embedding map',
    label: 'Toggle box selection',
  },
  'embedding.leiden': {
    scope: 'embedding',
    section: 'Embedding map',
    label: 'Toggle Leiden community colours',
    keywords: ['communities', 'clusters'],
  },
};

export const KEYMAP_REGISTRY: readonly KeymapEntry[] = (Object.keys(keymap) as Binding[]).map(
  (id) => ({
    id,
    chord: keymap[id],
    ...KEYMAP_META[id],
  }),
);

export type NavBinding = Extract<Binding, `nav.${string}`>;

export interface NavChordRoute {
  readonly id: NavBinding;
  readonly secondKey: string;
  readonly href: string;
  readonly label: string;
}

export const NAV_CHORD_ROUTES: readonly NavChordRoute[] = [
  { id: 'nav.query', secondKey: 'Q', href: '/query', label: 'Query' },
  { id: 'nav.explore', secondKey: 'E', href: '/explore', label: 'Explore' },
  { id: 'nav.browse', secondKey: 'B', href: '/browse', label: 'Browse' },
  { id: 'nav.datasets', secondKey: 'D', href: '/datasets', label: 'Datasets' },
  { id: 'nav.sources', secondKey: 'S', href: '/sources', label: 'Sources' },
  { id: 'nav.ontology', secondKey: 'O', href: '/workbench/ontology', label: 'Ontology' },
  { id: 'nav.thesaurus', secondKey: 'T', href: '/workbench/thesaurus', label: 'Thesaurus' },
  { id: 'nav.shapes', secondKey: 'H', href: '/workbench/shapes', label: 'SHACL shapes' },
  { id: 'nav.memory', secondKey: 'M', href: '/memory', label: 'Memory' },
  { id: 'nav.ask', secondKey: 'A', href: '/ask', label: 'Ask' },
];

export const NAV_CHORD_BY_KEY: ReadonlyMap<string, NavChordRoute> = new Map(
  NAV_CHORD_ROUTES.map((r) => [r.secondKey.toUpperCase(), r]),
);

const KEY_LABELS: Record<string, [mac: string, other: string]> = {
  mod: ['⌘', 'Ctrl'],
  ctrl: ['⌃', 'Ctrl'],
  alt: ['⌥', 'Alt'],
  shift: ['⇧', 'Shift'],
  enter: ['↵', 'Enter'],
  esc: ['Esc', 'Esc'],
  escape: ['Esc', 'Esc'],
};

const ARIA_MODS: Record<string, [mac: string, other: string]> = {
  mod: ['Meta', 'Control'],
  ctrl: ['Control', 'Control'],
  alt: ['Alt', 'Alt'],
  shift: ['Shift', 'Shift'],
};

/** Platform detection shared across `<Kbd>`, tooltips, and the command palette. */
export function isMacPlatform(
  nav: { platform?: string; userAgent?: string } | undefined = typeof navigator !== 'undefined'
    ? navigator
    : undefined,
): boolean {
  if (!nav) return false;
  const platform = nav.platform ?? '';
  if (/Mac|iPhone|iPad|iPod/i.test(platform)) return true;
  if (platform) return false;
  return /Mac OS X|Macintosh|iPhone|iPad/i.test(nav.userAgent ?? '');
}

/** Whether a chord represents a two-step sequence such as `G Q`. */
export function isSequenceChord(chord: string): boolean {
  return chord.includes(' ');
}

/** Split a chord (or sequence chord like `G Q`) into per-step display key tokens. */
export function shortcutSteps(chord: string, mac = isMacPlatform()): string[][] {
  return chord
    .trim()
    .split(/\s+/)
    .filter(Boolean)
    .map((step) =>
      step.split('+').map((part) => {
        const mapped = KEY_LABELS[part.toLowerCase()];
        if (mapped) return mapped[mac ? 0 : 1];
        return part.length === 1 ? part.toUpperCase() : part;
      }),
    );
}

/** Flat display tokens of a single chord (e.g. `Mod+Enter` -> `['⌘', '↵']` or `['Ctrl', 'Enter']`). */
export function shortcutTokens(chord: string, mac = isMacPlatform()): string[] {
  return shortcutSteps(chord, mac).flat();
}

/** Compact platform-aware string for tooltips and inline prose (e.g. `⌘↵` vs `Ctrl+Enter`). */
export function formatShortcut(chord: string, mac = isMacPlatform()): string {
  const steps = shortcutSteps(chord, mac);
  const joiner = mac ? '' : '+';
  return steps.map((step) => step.join(joiner)).join(' ');
}

/** Valid `aria-keyshortcuts` attribute value for a chord or binding. */
export function ariaKeyShortcuts(chord: string, mac = isMacPlatform()): string {
  return chord
    .trim()
    .split(/\s+/)
    .filter(Boolean)
    .map((step) =>
      step
        .split('+')
        .map((part) => {
          const mod = ARIA_MODS[part.toLowerCase()];
          if (mod) return mod[mac ? 0 : 1];
          return part.length === 1 ? part.toUpperCase() : part;
        })
        .join('+'),
    )
    .join(' ');
}

function isVisibleDialog(el: Element, doc: Document): boolean {
  if (el.tagName === 'DIALOG' && !el.hasAttribute('open')) return false;
  if (el.getAttribute('aria-modal') === 'false') return false;
  const view = doc.defaultView;
  const canCompute = view && typeof view.getComputedStyle === 'function';
  for (let cur: Element | null = el; cur; cur = cur.parentElement) {
    if (
      cur.hasAttribute('hidden') ||
      cur.getAttribute('aria-hidden') === 'true' ||
      cur.getAttribute('data-state') === 'closed'
    ) {
      return false;
    }
    if (canCompute) {
      const style = view.getComputedStyle(cur);
      if (
        style.display === 'none' ||
        style.visibility === 'hidden' ||
        style.visibility === 'collapse'
      ) {
        return false;
      }
    }
  }
  return true;
}

/** Whether any native `<dialog>` or visible ARIA/bits-ui modal dialog is currently open. */
export function hasOpenModal(
  doc: Document | undefined = typeof document !== 'undefined' ? document : undefined,
): boolean {
  if (!doc) return false;
  const candidates = doc.querySelectorAll(
    'dialog[open], [role="dialog"], [role="alertdialog"], [aria-modal="true"]',
  );
  for (const el of candidates) {
    if (isVisibleDialog(el, doc)) return true;
  }
  return false;
}

/** Match the active route pathname to its primary keymap scope. */
export function scopeForPath(pathname: string): KeymapScope | null {
  const clean = pathname.replace(/^.*?\/ui(?=\/|$)/, '') || '/';
  if (clean.startsWith('/query') || clean.startsWith('/graphql')) return 'query';
  if (clean.startsWith('/explore')) return 'explore';
  if (clean.startsWith('/browse')) return 'browse';
  if (clean.startsWith('/workbench/ontology')) return 'ontology';
  if (clean.startsWith('/workbench/shapes')) return 'shapes';
  if (clean.startsWith('/workbench/thesaurus')) return 'thesaurus';
  if (clean.startsWith('/similar/map')) return 'embedding';
  return null;
}

/** Match a single-step `KeyboardEvent` against a registered binding. */
export function matches(
  e: KeyboardEvent,
  id: Binding,
  opts: { ignoreShift?: boolean } = {},
): boolean {
  const chord = keymap[id];
  if (isSequenceChord(chord)) return false;
  if (e.defaultPrevented || e.isComposing) return false;

  const parts = chord.split('+');
  const key = parts.pop()!;
  const wantAlt = parts.includes('Alt');
  const wantShift = parts.includes('Shift');
  const wantMod = parts.includes('Mod');

  // Typing `?` requires Shift on US/UK layouts and no Shift on some European layouts.
  if (key === '?' && !wantShift && !wantAlt && !wantMod) {
    return !e.altKey && !e.ctrlKey && !e.metaKey && e.key === '?';
  }

  if (
    e.altKey !== wantAlt ||
    (!opts.ignoreShift && e.shiftKey !== wantShift) ||
    (e.metaKey || e.ctrlKey) !== wantMod
  ) {
    return false;
  }

  return (
    e.key.toUpperCase() === key.toUpperCase() ||
    (e.altKey && /^[A-Z]$/i.test(key) && e.code === 'Key' + key.toUpperCase()) ||
    (/^\d$/.test(key) && e.code === 'Digit' + key)
  );
}

/** Match an unmodified non-chord navigation/dismiss key such as `Escape`, `Delete`, or `Backspace`. */
export function isPlainKey(e: KeyboardEvent, key: string): boolean {
  return (
    !e.defaultPrevented &&
    !e.isComposing &&
    !e.ctrlKey &&
    !e.metaKey &&
    !e.altKey &&
    !e.shiftKey &&
    e.key === key
  );
}

export function editorKey(id: 'query.format' | 'query.pattern'): string {
  return keymap[id].replaceAll('+', '-').replace(/[A-Z]$/, (x) => x.toLowerCase());
}

function normalizeChordForCheck(chord: string): string {
  return chord
    .trim()
    .split(/\s+/)
    .map((step) => {
      const parts = step.split('+').map((p) => p.trim());
      const key = (parts.pop() ?? '').toUpperCase();
      const mods = parts
        .map((m) => m[0].toUpperCase() + m.slice(1).toLowerCase())
        .sort()
        .join('+');
      return mods ? `${mods}+${key}` : key;
    })
    .join(' ');
}

export interface KeymapConflict {
  readonly chord: string;
  readonly a: string;
  readonly b: string;
  readonly reason: string;
}

/**
 * Validate keymap uniqueness and scope rules:
 * - No duplicate chord within the same scope
 * - No collision between a global shortcut and any scoped shortcut
 * - No distinct actions sharing a chord across scopes
 * - No single-key binding colliding with a sequence chord's prefix key (e.g. bare `G`)
 */
export type ConflictCheckEntry = {
  readonly id: string;
  readonly chord: string;
  readonly scope: KeymapScope;
};

export function findKeymapConflicts(
  entries: readonly ConflictCheckEntry[] = KEYMAP_REGISTRY,
): KeymapConflict[] {
  const conflicts: KeymapConflict[] = [];
  const byChord = new Map<string, ConflictCheckEntry[]>();
  const sequencePrefixes = new Map<string, ConflictCheckEntry[]>();

  for (const entry of entries) {
    const norm = normalizeChordForCheck(entry.chord);
    const list = byChord.get(norm) ?? [];
    list.push(entry);
    byChord.set(norm, list);
    if (isSequenceChord(norm)) {
      const prefix = norm.split(' ')[0];
      const seqs = sequencePrefixes.get(prefix) ?? [];
      seqs.push(entry);
      sequencePrefixes.set(prefix, seqs);
    }
  }

  for (const [norm, list] of byChord) {
    if (!isSequenceChord(norm) && sequencePrefixes.has(norm)) {
      const seqs = sequencePrefixes.get(norm)!;
      for (const entry of list) {
        for (const seq of seqs) {
          conflicts.push({
            chord: entry.chord,
            a: entry.id,
            b: seq.id,
            reason: `single-key binding collides with sequence prefix "${norm}"`,
          });
        }
      }
    }
    if (list.length < 2) continue;
    for (let i = 0; i < list.length; i++) {
      for (let j = i + 1; j < list.length; j++) {
        const a = list[i];
        const b = list[j];
        const actionA = a.id.split('.')[1];
        const actionB = b.id.split('.')[1];
        if (a.scope === b.scope) {
          conflicts.push({
            chord: b.chord,
            a: a.id,
            b: b.id,
            reason: `duplicate chord in scope "${a.scope}"`,
          });
        } else if (a.scope === 'global' || b.scope === 'global') {
          conflicts.push({
            chord: b.chord,
            a: a.id,
            b: b.id,
            reason: 'global shortcut overlaps scoped shortcut',
          });
        } else if (actionA !== actionB) {
          conflicts.push({
            chord: b.chord,
            a: a.id,
            b: b.id,
            reason: `different actions (${actionA} vs ${actionB}) share chord`,
          });
        }
      }
    }
  }
  return conflicts;
}

export type ChordEventResult =
  | { readonly kind: 'pending'; readonly prefix: 'G' }
  | { readonly kind: 'matched'; readonly route: NavChordRoute }
  | { readonly kind: 'cancelled' }
  | { readonly kind: 'ignored' };

export interface ChordTrackerOptions {
  /** Milliseconds before an unfinished `G` prefix times out. Defaults to 1000 ms. */
  timeoutMs?: number;
  /** Called whenever the pending prefix changes (`'G'` or `null`). */
  onChange?: (prefix: 'G' | null) => void;
}

const MODIFIER_ONLY_KEYS = new Set(['Shift', 'Control', 'Alt', 'Meta']);

/**
 * Pure state machine for Linear-style `G <key>` navigation chords with timeout
 * and Escape cancellation.
 */
export function createChordTracker(options: ChordTrackerOptions = {}) {
  const timeoutMs = options.timeoutMs ?? 1000;
  let pending: 'G' | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;

  function setPending(next: 'G' | null) {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    if (pending !== next) {
      pending = next;
      options.onChange?.(pending);
    }
    if (pending !== null) {
      timer = setTimeout(() => {
        timer = null;
        if (pending !== null) {
          pending = null;
          options.onChange?.(null);
        }
      }, timeoutMs);
    }
  }

  return {
    get pending(): 'G' | null {
      return pending;
    },
    cancel() {
      setPending(null);
    },
    handleKey(
      e: Pick<
        KeyboardEvent,
        | 'key'
        | 'ctrlKey'
        | 'metaKey'
        | 'altKey'
        | 'shiftKey'
        | 'repeat'
        | 'isComposing'
        | 'defaultPrevented'
      >,
    ): ChordEventResult {
      if (e.defaultPrevented || e.isComposing) return { kind: 'ignored' };

      if (pending === 'G') {
        if (MODIFIER_ONLY_KEYS.has(e.key)) return { kind: 'ignored' };
        if (e.key === 'Escape') {
          setPending(null);
          return { kind: 'cancelled' };
        }
        if (e.ctrlKey || e.metaKey || e.altKey) {
          setPending(null);
          return { kind: 'ignored' };
        }
        const route = NAV_CHORD_BY_KEY.get(e.key.toUpperCase());
        setPending(null);
        if (route) return { kind: 'matched', route };
        return { kind: 'ignored' };
      }

      if (
        !e.repeat &&
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey &&
        !e.shiftKey &&
        e.key.toLowerCase() === 'g'
      ) {
        setPending('G');
        return { kind: 'pending', prefix: 'G' };
      }

      return { kind: 'ignored' };
    },
    destroy() {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      pending = null;
    },
  };
}
