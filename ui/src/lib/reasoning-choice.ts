// The choices of a reasoning selector and the `reasoning=` and `reasoningProfile=` values
// they send (spec F17 §2.1), shared by the Query page, Ask and the facets.
import type { QueryTimeProfile, Reasoning, ReasoningMode } from './api';

/** A selector's value: empty for the dataset's default, `false` for the asserted data. */
export type ReasoningChoice = '' | 'false' | ReasoningMode;
/** A profile selector's value: empty for the dataset's profile. */
export type ProfileChoice = '' | QueryTimeProfile;

export const REASONING_CHOICES: { value: ReasoningChoice; label: string; title: string }[] = [
  { value: '', label: 'Dataset default', title: "The dataset's query-time default" },
  { value: 'false', label: 'Off', title: 'The asserted data alone (reasoning=false)' },
  {
    value: 'materialized',
    label: 'Materialized',
    title: 'The materialized inferences (reasoning=materialized)',
  },
  {
    value: 'demand',
    label: 'Demand',
    title: 'Derive the facts the query needs while it runs (reasoning=demand)',
  },
  {
    value: 'auto',
    label: 'Auto',
    title: 'Read a fresh materialization, else derive on demand (reasoning=auto)',
  },
];

export const PROFILE_CHOICES: { value: ProfileChoice; label: string }[] = [
  { value: '', label: 'Dataset profile' },
  { value: 'rdfs', label: 'RDFS' },
  { value: 'rdfs-simple', label: 'RDFS simple' },
  { value: 'owl-rl', label: 'OWL 2 RL' },
  { value: 'owl-ql', label: 'OWL 2 QL' },
];

export const isReasoningChoice = (v: unknown): v is ReasoningChoice =>
  REASONING_CHOICES.some((c) => c.value === v);
export const isProfileChoice = (v: unknown): v is ProfileChoice =>
  PROFILE_CHOICES.some((c) => c.value === v);

/** Whether a mode derives at query time, which is when a profile applies. */
export const derivesAtQueryTime = (r: unknown): r is 'demand' | 'auto' =>
  r === 'demand' || r === 'auto';

/** `reasoning=` of a choice: none for the dataset's default. */
export const reasoningOf = (c: ReasoningChoice): Reasoning | undefined =>
  c === '' ? undefined : c === 'false' ? false : c;

/** `reasoningProfile=` that goes with a `reasoning=` value: only demand and auto take one. */
export const profileOf = (
  r: Reasoning | null | undefined,
  profile: ProfileChoice,
): QueryTimeProfile | undefined => (derivesAtQueryTime(r) && profile ? profile : undefined);

/** What a read said about reasoning, for a badge; null when it left the dataset's default. */
export function reasoningBadge(
  r: Reasoning | null | undefined,
  profile?: QueryTimeProfile | null,
): { text: string; title: string } | null {
  if (r == null) return null;
  const value = r === true ? 'materialized' : r === false ? 'false' : r;
  const choice = REASONING_CHOICES.find((c) => c.value === value);
  if (!choice) return null;
  if (value === 'false') return { text: 'No inferences', title: choice.title };
  const rules =
    derivesAtQueryTime(r) && profile
      ? (PROFILE_CHOICES.find((c) => c.value === profile)?.label ?? profile)
      : '';
  return {
    text: rules ? `${choice.label} · ${rules}` : choice.label,
    title: rules ? `${choice.title}, with the ${rules} rules` : choice.title,
  };
}
