// The reasoning mode the person reads with, which the Query page's options, Ask and
// Explore's facets share, so that an answer or a count agrees with the query it opens as.
import type { QueryTimeProfile, Reasoning } from './api';
import {
  derivesAtQueryTime,
  isProfileChoice,
  isReasoningChoice,
  profileOf,
  reasoningOf,
  type ProfileChoice,
  type ReasoningChoice,
} from './reasoning-choice';
import { load, save } from './storage';

export const REASONING_KEY = 'sparkles.reasoning';

type Saved = { mode: ReasoningChoice; profile: ProfileChoice };
/** What the Query page kept with its own settings before the mode was shared. */
type Legacy = { inferences?: unknown; reasoningMode?: unknown; reasoningProfile?: unknown };

function read(): Saved {
  const own = load<Partial<Saved> | null>(REASONING_KEY, null);
  if (own)
    return {
      mode: isReasoningChoice(own.mode) ? own.mode : '',
      profile: isProfileChoice(own.profile) ? own.profile : '',
    };
  const old =
    load<Legacy | null>('sparkles.querySettings', null) ??
    load<Legacy | null>('sparkles.queryTabs', null);
  const taken: Saved = {
    // a page saved before the selector kept only whether to use inferences
    mode: isReasoningChoice(old?.reasoningMode)
      ? old.reasoningMode
      : old?.inferences === false
        ? 'false'
        : '',
    profile: isProfileChoice(old?.reasoningProfile) ? old.reasoningProfile : '',
  };
  // the Query page writes its settings again without the mode, so it moves here at once
  if (taken.mode || taken.profile) save(REASONING_KEY, taken);
  return taken;
}

export class ReasoningPref {
  #saved = $state<Saved>(read());

  get mode(): ReasoningChoice {
    return this.#saved.mode;
  }
  set mode(mode: ReasoningChoice) {
    this.#set({ mode, profile: this.#saved.profile });
  }
  /** The profile of the demand and auto modes, kept while another mode is chosen. */
  get profile(): ProfileChoice {
    return this.#saved.profile;
  }
  set profile(profile: ProfileChoice) {
    this.#set({ mode: this.#saved.mode, profile });
  }

  /** Whether the mode takes a profile. */
  get queryTime(): boolean {
    return derivesAtQueryTime(this.#saved.mode);
  }
  /** `reasoning=` for a request; undefined leaves the dataset's default. */
  get reasoning(): Reasoning | undefined {
    return reasoningOf(this.#saved.mode);
  }
  /** `reasoningProfile=` for a request. */
  get reasoningProfile(): QueryTimeProfile | undefined {
    return profileOf(this.reasoning, this.#saved.profile);
  }
  /** Both as members of a request body, without the ones that are not set. */
  body(): { reasoning?: Reasoning; reasoningProfile?: QueryTimeProfile } {
    const { reasoning, reasoningProfile } = this;
    return {
      ...(reasoning !== undefined ? { reasoning } : {}),
      ...(reasoningProfile ? { reasoningProfile } : {}),
    };
  }

  #set(next: Saved) {
    this.#saved = next;
    save(REASONING_KEY, next);
  }
}

export const reasoningPref = new ReasoningPref();
