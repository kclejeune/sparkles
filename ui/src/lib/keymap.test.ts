import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  ariaKeyShortcuts,
  createChordTracker,
  findKeymapConflicts,
  formatShortcut,
  isMacPlatform,
  isSequenceChord,
  KEYMAP_META,
  KEYMAP_REGISTRY,
  keymap,
  matches,
  NAV_CHORD_ROUTES,
  scopeForPath,
  shortcutSteps,
  shortcutTokens,
  type Binding,
  type KeymapEntry,
} from './keymap';

function keyEvent(init: KeyboardEventInit & { key: string }): KeyboardEvent {
  const ev = {
    key: init.key,
    code: init.code ?? '',
    ctrlKey: init.ctrlKey ?? false,
    metaKey: init.metaKey ?? false,
    altKey: init.altKey ?? false,
    shiftKey: init.shiftKey ?? false,
    repeat: init.repeat ?? false,
    isComposing: init.isComposing ?? false,
    defaultPrevented: false,
    preventDefault() {
      this.defaultPrevented = true;
    },
  };
  return ev as unknown as KeyboardEvent;
}

afterEach(() => {
  vi.useRealTimers();
});

describe('keymap registry uniqueness and scoping', () => {
  it('registers metadata for every binding in keymap and has zero conflicts', () => {
    const ids = Object.keys(keymap) as Binding[];
    expect(KEYMAP_REGISTRY).toHaveLength(ids.length);
    for (const id of ids) {
      expect(KEYMAP_META[id]).toBeDefined();
      expect(KEYMAP_META[id].label.length).toBeGreaterThan(0);
    }
    expect(findKeymapConflicts()).toEqual([]);
  });

  it('resolves former Shift+M and E conflicts and removes inert #/? launcher prefixes', () => {
    expect(keymap['explore.map']).toBe('Shift+M');
    expect(keymap['embedding.leiden']).toBe('Shift+C');
    expect(keymap['browse.edit']).toBe('E');
    expect(keymap['query.patternEdge']).toBe('Shift+E');
    expect(keymap['global.shortcuts']).toBe('?');
    expect(Object.values(keymap)).not.toContain('#');
  });

  it('detects duplicate chords in the same scope, global overlap, cross-scope action conflicts, and sequence prefix collisions', () => {
    const sample = [
      { id: 'global.shortcuts', chord: '?', scope: 'global' as const },
      { id: 'query.paths', chord: '?', scope: 'query' as const },
      { id: 'explore.map', chord: 'Shift+M', scope: 'explore' as const },
      { id: 'explore.filters', chord: 'Shift+M', scope: 'explore' as const },
      { id: 'embedding.leiden', chord: 'Shift+M', scope: 'embedding' as const },
      { id: 'nav.query', chord: 'G Q', scope: 'global' as const },
      { id: 'browse.edit', chord: 'G', scope: 'browse' as const },
    ];
    const conflicts = findKeymapConflicts(sample);
    expect(conflicts.some((c) => c.reason.includes('global shortcut overlaps'))).toBe(true);
    expect(conflicts.some((c) => c.reason.includes('duplicate chord in scope "explore"'))).toBe(
      true,
    );
    expect(conflicts.some((c) => c.reason.includes('different actions'))).toBe(true);
    expect(conflicts.some((c) => c.reason.includes('collides with sequence prefix "G"'))).toBe(
      true,
    );
  });

  it('reports every conflicting sequence when a single-key binding collides with multiple sequences sharing a prefix', () => {
    const conflicts = findKeymapConflicts([
      { id: 'nav.query', chord: 'G Q', scope: 'global' },
      { id: 'nav.browse', chord: 'G B', scope: 'global' },
      { id: 'browse.edit', chord: 'G', scope: 'browse' },
    ]);
    expect(conflicts).toEqual([
      {
        chord: 'G',
        a: 'browse.edit',
        b: 'nav.query',
        reason: 'single-key binding collides with sequence prefix "G"',
      },
      {
        chord: 'G',
        a: 'browse.edit',
        b: 'nav.browse',
        reason: 'single-key binding collides with sequence prefix "G"',
      },
    ]);
  });

  it('allows identical actions across distinct non-global scopes (e.g. undo/redo/history/paths)', () => {
    const entries: KeymapEntry[] = [
      { id: 'query.history', chord: 'H', scope: 'query', section: 'Query', label: 'History' },
      { id: 'explore.history', chord: 'H', scope: 'explore', section: 'Explore', label: 'History' },
      {
        id: 'ontology.undo',
        chord: 'Mod+Z',
        scope: 'ontology',
        section: 'Workbench',
        label: 'Undo',
      },
      { id: 'shapes.undo', chord: 'Mod+Z', scope: 'shapes', section: 'Workbench', label: 'Undo' },
    ];
    expect(findKeymapConflicts(entries)).toEqual([]);
  });
});

describe('platform detection and formatting', () => {
  it('detects macOS vs Linux/Windows platforms', () => {
    expect(isMacPlatform({ platform: 'MacIntel' })).toBe(true);
    expect(isMacPlatform({ platform: 'iPhone' })).toBe(true);
    expect(isMacPlatform({ platform: 'Linux x86_64' })).toBe(false);
    expect(isMacPlatform({ platform: 'Win32' })).toBe(false);
    expect(
      isMacPlatform({ platform: '', userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X)' }),
    ).toBe(true);
  });

  it('formats modifier chords and sequences per platform', () => {
    expect(shortcutSteps('Mod+Enter', true)).toEqual([['⌘', '↵']]);
    expect(shortcutSteps('Mod+Enter', false)).toEqual([['Ctrl', 'Enter']]);
    expect(shortcutSteps('Shift+Alt+F', true)).toEqual([['⇧', '⌥', 'F']]);
    expect(shortcutSteps('Shift+Alt+F', false)).toEqual([['Shift', 'Alt', 'F']]);
    expect(shortcutSteps('G Q', true)).toEqual([['G'], ['Q']]);
    expect(shortcutTokens('Mod+K', true)).toEqual(['⌘', 'K']);
    expect(formatShortcut('Mod+Enter', true)).toBe('⌘↵');
    expect(formatShortcut('Mod+Enter', false)).toBe('Ctrl+Enter');
    expect(formatShortcut('Shift+Alt+F', true)).toBe('⇧⌥F');
    expect(formatShortcut('Shift+Alt+F', false)).toBe('Shift+Alt+F');
    expect(formatShortcut('G Q', false)).toBe('G Q');
    expect(ariaKeyShortcuts('Mod+Enter', true)).toBe('Meta+Enter');
    expect(ariaKeyShortcuts('Mod+Enter', false)).toBe('Control+Enter');
    expect(ariaKeyShortcuts('G Q', false)).toBe('G Q');
    expect(isSequenceChord('G Q')).toBe(true);
    expect(isSequenceChord('Mod+K')).toBe(false);
  });

  it('maps routes to their keymap scopes', () => {
    expect(scopeForPath('/ui/query')).toBe('query');
    expect(scopeForPath('/ui/graphql')).toBe('query');
    expect(scopeForPath('/ui/explore')).toBe('explore');
    expect(scopeForPath('/ui/browse')).toBe('browse');
    expect(scopeForPath('/ui/workbench/ontology')).toBe('ontology');
    expect(scopeForPath('/ui/workbench/shapes')).toBe('shapes');
    expect(scopeForPath('/ui/workbench/thesaurus')).toBe('thesaurus');
    expect(scopeForPath('/ui/similar/map')).toBe('embedding');
    expect(scopeForPath('/ui/datasets')).toBeNull();
  });
});

describe('matches()', () => {
  it('matches `?` with or without shiftKey for international keyboard layouts', () => {
    expect(matches(keyEvent({ key: '?', shiftKey: true }), 'global.shortcuts')).toBe(true);
    expect(matches(keyEvent({ key: '?', shiftKey: false }), 'global.shortcuts')).toBe(true);
    expect(matches(keyEvent({ key: '?', ctrlKey: true }), 'global.shortcuts')).toBe(false);
  });

  it('matches modifier chords, digit codes, and ignores sequence chords', () => {
    expect(matches(keyEvent({ key: 'Enter', ctrlKey: true }), 'query.run')).toBe(true);
    expect(matches(keyEvent({ key: 'Enter', metaKey: true }), 'query.run')).toBe(true);
    expect(matches(keyEvent({ key: 'Enter' }), 'query.run')).toBe(false);
    expect(matches(keyEvent({ key: 'π', altKey: true, code: 'KeyP' }), 'query.pattern')).toBe(true);
    expect(matches(keyEvent({ key: '!', shiftKey: true, code: 'Digit1' }), 'lens.size')).toBe(true);
    expect(matches(keyEvent({ key: 'g' }), 'nav.query')).toBe(false);
  });

  it('respects ignoreShift option and defaultPrevented', () => {
    expect(
      matches(keyEvent({ key: 'J', shiftKey: true }), 'query.patternJoin', { ignoreShift: true }),
    ).toBe(true);
    const ev = keyEvent({ key: 'e', cancelable: true });
    ev.preventDefault();
    expect(matches(ev, 'browse.edit')).toBe(false);
  });
});

describe('Linear-style G chord tracker', () => {
  it('matches every G navigation route and notifies pending state', () => {
    vi.useFakeTimers();
    const seen: ('G' | null)[] = [];
    const tracker = createChordTracker({ timeoutMs: 800, onChange: (p) => seen.push(p) });

    for (const route of NAV_CHORD_ROUTES) {
      expect(tracker.handleKey(keyEvent({ key: 'g' }))).toEqual({ kind: 'pending', prefix: 'G' });
      expect(tracker.pending).toBe('G');
      const res = tracker.handleKey(keyEvent({ key: route.secondKey.toLowerCase() }));
      expect(res).toEqual({ kind: 'matched', route });
      expect(tracker.pending).toBeNull();
    }
    expect(seen.filter((x) => x === 'G')).toHaveLength(NAV_CHORD_ROUTES.length);
    tracker.destroy();
  });

  it('cancels on Escape, timeout, unknown second key, or modifier chord', () => {
    vi.useFakeTimers();
    const changes: ('G' | null)[] = [];
    const tracker = createChordTracker({ timeoutMs: 500, onChange: (p) => changes.push(p) });

    // Escape cancels
    expect(tracker.handleKey(keyEvent({ key: 'g' }))).toEqual({ kind: 'pending', prefix: 'G' });
    expect(tracker.handleKey(keyEvent({ key: 'Escape' }))).toEqual({ kind: 'cancelled' });
    expect(tracker.pending).toBeNull();

    // Timeout cancels
    expect(tracker.handleKey(keyEvent({ key: 'g' }))).toEqual({ kind: 'pending', prefix: 'G' });
    vi.advanceTimersByTime(500);
    expect(tracker.pending).toBeNull();
    expect(tracker.handleKey(keyEvent({ key: 'q' }))).toEqual({ kind: 'ignored' });

    // Unknown second key cancels cleanly
    expect(tracker.handleKey(keyEvent({ key: 'g' }))).toEqual({ kind: 'pending', prefix: 'G' });
    expect(tracker.handleKey(keyEvent({ key: 'z' }))).toEqual({ kind: 'ignored' });
    expect(tracker.pending).toBeNull();

    // Modifier-only key keeps waiting; Ctrl+K cancels
    expect(tracker.handleKey(keyEvent({ key: 'g' }))).toEqual({ kind: 'pending', prefix: 'G' });
    expect(tracker.handleKey(keyEvent({ key: 'Shift', shiftKey: true }))).toEqual({
      kind: 'ignored',
    });
    expect(tracker.pending).toBe('G');
    expect(tracker.handleKey(keyEvent({ key: 'k', ctrlKey: true }))).toEqual({ kind: 'ignored' });
    expect(tracker.pending).toBeNull();

    // Shift+G does NOT start a G chord (reserved for explore.filters)
    expect(tracker.handleKey(keyEvent({ key: 'G', shiftKey: true }))).toEqual({ kind: 'ignored' });
    expect(tracker.pending).toBeNull();

    tracker.destroy();
  });
});
