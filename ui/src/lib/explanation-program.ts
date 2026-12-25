// Whether the explanation route can derive under the program that compared a preview's
// inferences. The two routes choose their program differently: a comparison uses the
// recorded profile, extras and inputs, or a named profile over the default inputs, while an
// explanation lets the dataset's query-time setting replace the profile and the inputs.

import * as api from './api';
import type { QueryReasoningConfig, ReasoningStatus, ReasonInputs } from './api';

export type ProgramMatch =
  | {
      ok: true;
      /** The profile to name in the request, or undefined for the recorded rules. */
      profile: string | undefined;
      inputs: ReasonInputs;
    }
  | { ok: false; message: string };

const DEFAULT_INPUTS: ReasonInputs = {
  dataGraphs: ['default'],
  ontologyGraphs: [],
  imports: 'dataset',
};

/** The profiles an explanation request can name with the program they stand for. */
const NAMED = ['rdfs', 'rdfs-simple', 'owl-rl'];

const sorted = (values: unknown[] | undefined) =>
  [...new Set((values ?? []).map((v) => JSON.stringify(v)))].sort();

/** The graphs the inputs name. Imports can lead to others. */
export const namedGraphs = (i: ReasonInputs) => new Set([...i.dataGraphs, ...i.ontologyGraphs]);

function filled(i: Partial<ReasonInputs> | null | undefined): ReasonInputs {
  return {
    ...DEFAULT_INPUTS,
    ...i,
    dataGraphs: i?.dataGraphs ?? DEFAULT_INPUTS.dataGraphs,
    ontologyGraphs: i?.ontologyGraphs ?? [],
    imports: i?.imports ?? 'dataset',
  };
}

const inputsKey = (i: ReasonInputs) =>
  JSON.stringify([
    [...namedGraphs(i)].sort(),
    i.imports,
    sorted(i.locationMapping),
    sorted(i.skipImports),
    i.maxImports ?? 100,
  ]);

type Extras = Pick<ReasoningStatus, 'vocabularies' | 'geoDefaultGeometry'> | null;
const extrasKey = (e: Extras) =>
  JSON.stringify([sorted(e?.vocabularies), e?.geoDefaultGeometry ?? false]);

const refuse = (why: string): ProgramMatch => ({
  ok: false,
  message: `The proof cannot be verified, because ${why}.`,
});

/** `profile` is the comparison's: a named one, or '' for the recorded program. */
export function matchProgram(
  profile: string,
  record: ReasoningStatus | null,
  setting: QueryReasoningConfig | null,
): ProgramMatch {
  if (!profile && !record) return refuse('the dataset records no rule program');
  const compared = {
    profile: profile || record!.profile,
    extras: profile ? null : record,
    inputs: filled(profile ? null : record!.inputs),
  };
  const named = NAMED.includes(compared.profile);
  // rule text cannot be sent, so nothing may stand in front of the recorded rules
  if (!named && (profile || setting?.profile || setting?.requestedProfile || setting?.rules))
    return refuse('explanations use another rule program than the preview');
  const used = {
    extras: record?.profile === compared.profile ? record : null,
    inputs: filled(setting?.inputs ?? record?.inputs),
  };
  if (compared.inputs.invalid || used.inputs.invalid)
    return refuse('the input graphs of the rule program cannot be read');
  if (extrasKey(used.extras) !== extrasKey(compared.extras))
    return refuse('explanations use other rule vocabularies than the preview');
  if (inputsKey(used.inputs) !== inputsKey(compared.inputs))
    return refuse('explanations read other input graphs than the preview');
  return { ok: true, profile: named ? compared.profile : undefined, inputs: compared.inputs };
}

/** Read what the explanation route would use for `ds`, and match it. */
export async function explanationProgram(
  ds: string,
  profile: string,
  signal?: AbortSignal,
): Promise<ProgramMatch> {
  const [record, setting] = await Promise.all([
    api.reasonStatus(ds),
    api.queryReasoningStatus(ds, signal),
  ]);
  return matchProgram(profile, record, setting);
}
