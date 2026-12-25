// Command IDs own their displayed chords. Local handlers use the same bindings
// when focus or a CodeMirror keymap determines whether the command applies.
export const keymap = {
  'search.page': '/',
  'dataset.switch': '#',
  'saved.open': '?',
  'ask.open': 'Shift+A',
  'query.run': 'Mod+Enter',
  'query.format': 'Shift+Alt+F',
  'query.pattern': 'Alt+P',
  'query.history': 'H',
  'query.paths': 'Shift+P',
  'explore.map': 'Shift+M',
  'explore.filters': 'Shift+G',
  'explore.facets': 'Shift+F',
  'explore.paths': 'Shift+P',
  'explore.why': 'W',
  'explore.history': 'H',
  'explore.graphHistory': 'Shift+H',
  'validation.next': 'Shift+V',
  'validation.open': 'V',
  'embedding.lasso': 'L',
  'embedding.box': 'B',
  'embedding.leiden': 'Shift+M',
  'lens.menu': 'Shift+L',
  'lens.size': 'Shift+1',
  'lens.colour': 'Shift+2',
  'lens.badge': 'Shift+3',
  'lens.edge': 'Shift+4',
} as const;
export type Binding = keyof typeof keymap;
export function matches(e: KeyboardEvent, id: Binding) {
  const parts = keymap[id].split('+');
  const key = parts.pop()!;
  if (
    e.defaultPrevented ||
    e.isComposing ||
    e.altKey !== parts.includes('Alt') ||
    e.shiftKey !== parts.includes('Shift') ||
    (e.metaKey || e.ctrlKey) !== parts.includes('Mod')
  )
    return false;
  return (
    e.key.toUpperCase() === key.toUpperCase() ||
    (e.altKey && e.code === 'Key' + key) ||
    (/^\d$/.test(key) && e.code === 'Digit' + key)
  );
}
export function editorKey(id: 'query.format' | 'query.pattern') {
  return keymap[id].replaceAll('+', '-').replace(/[A-Z]$/, (x) => x.toLowerCase());
}
