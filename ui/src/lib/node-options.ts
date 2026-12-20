import type { FieldConflict } from './forms-api';
import type { Term } from './api';
import { checkField, fieldKey, type Constraints, type FormField, type Widget } from './forms';

type Member = {
  id: string;
  common: boolean;
  label?: string | null;
  widget: Widget;
  constraints: Constraints & Record<string, unknown>;
};
export type NodeChoice = {
  kind: 'or' | 'xone';
  options: { shape: string; label?: string | null; fields: Member[] }[];
};
export type ChoiceModel = { fields: FormField[]; alternatives?: NodeChoice[] };
export type Selection = Record<string, number[]>;

// The visible option can hide a field or copy it to specialize the widget.
// changeSet reads the original fields on the root or the stored child.
export function conflictField(
  model: ChoiceModel | null,
  nodes: Record<string, ChoiceModel>,
  conflict: FieldConflict,
) {
  const owner = conflict.node?.type === 'bnode' ? nodes[conflict.node.value] : model;
  return owner?.fields.find((field) => field.id === conflict.id);
}

function specialize(field: FormField, member: Member): FormField {
  return {
    ...field,
    label: member.label || field.label,
    editor: undefined,
    widget: member.widget,
    constraints: member.constraints,
  };
}

export function initialOptions(model: ChoiceModel) {
  return (model.alternatives ?? []).map((group) => {
    const i = group.options.findIndex((option) =>
      option.fields.every((member) => {
        const f = model.fields.find((f) => f.id === member.id);
        return (
          f &&
          !checkField(
            specialize(f, member),
            f.values.map((v) => v.term),
          ).length
        );
      }),
    );
    return Math.max(0, i);
  });
}

/** Keep the original permissions, graph values and IDs even when the widget changes. */
export function optionFields(model: ChoiceModel, picks: number[] = []) {
  if (!model.alternatives?.length) return model.fields;
  const exclusive = new Set<string>();
  const chosen = new Map<string, Member>();
  for (const [i, group] of model.alternatives.entries()) {
    for (const o of group.options) for (const m of o.fields) if (!m.common) exclusive.add(m.id);
    for (const m of group.options[picks[i] ?? 0].fields) chosen.set(m.id, m);
  }
  return model.fields.flatMap((f) => {
    const member = chosen.get(f.id);
    if (member) return [specialize(f, member)];
    return exclusive.has(f.id) ? [] : [f];
  });
}

export function optionChecks(
  model: ChoiceModel,
  picks: number[] = [],
  node: string | null,
  current: Record<string, (Term | null)[]>,
) {
  const checks: FormField[] = [];
  const ambiguous: string[] = [];
  for (const [i, group] of (model.alternatives ?? []).entries()) {
    const selected = group.options[picks[i] ?? 0];
    for (const m of selected.fields) {
      const f = model.fields.find((f) => f.id === m.id);
      if (!f) continue;
      if (m.common) checks.push(f);
      checks.push(specialize(f, m));
    }
    // Server-only tests cannot prove that two alternatives match.
    if (
      group.kind === 'xone' &&
      group.options.filter((o) =>
        o.fields.every((m) => {
          const f = model.fields.find((f) => f.id === m.id);
          return (
            f &&
            !m.constraints.server?.length &&
            !m.constraints.class?.length &&
            !m.constraints.node?.length &&
            !checkField(specialize(f, m), current[fieldKey(node, m.id)] ?? []).length
          );
        }),
      ).length > 1
    )
      ambiguous.push(fieldKey(node, selected.fields[0].id));
  }
  return { checks, ambiguous };
}
