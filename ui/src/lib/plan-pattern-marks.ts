// The marks a plan's operator puts on the query's text in the editor. The page sends the
// ranges for the text it knows, and any edit drops them, since they are of the text before.

import { StateEffect, StateField, type Extension } from '@codemirror/state';
import { Decoration, EditorView, type DecorationSet } from '@codemirror/view';
import type { Range } from './pattern';

/** Replace the marks. */
export const setPlanMarks = StateEffect.define<Range[]>();

const mark = Decoration.mark({ class: 'cm-plan-mark' });

/** The ranges that fit a document of `length` UTF-16 units, clipped and not empty. */
export const clipped = (ranges: Range[], length: number): Range[] =>
  ranges
    .map((r) => ({ from: Math.max(0, r.from), to: Math.min(length, r.to) }))
    .filter((r) => r.from < r.to);

export const planMarkField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(deco, tr) {
    if (tr.docChanged) deco = Decoration.none;
    for (const e of tr.effects)
      if (e.is(setPlanMarks))
        deco = Decoration.set(
          clipped(e.value, tr.state.doc.length).map((r) => mark.range(r.from, r.to)),
          true,
        );
    return deco;
  },
  provide: (f) => EditorView.decorations.from(f),
});

const theme = EditorView.theme({
  // an outline as well as a tint, so the mark does not rest on colour alone
  '.cm-plan-mark': {
    backgroundColor: 'color-mix(in srgb, var(--spark) 20%, transparent)',
    boxShadow: 'inset 0 -2px 0 var(--spark)',
    borderRadius: '2px',
  },
});

/** The editor extensions for the marks of a plan. */
export const planMarks = (): Extension => [planMarkField, theme];
