// Shared helpers for server-wide layered settings sections (Models and Notifications):
// write-only secret field adapters and optimistic-ETag writes with explicit caller-owned
// mutations and reloaders.
import { cachedServerInfo } from './api';
import { toasts } from './app.svelte';
import { secretState, type SecretInfo } from './models-settings';
import {
  entryLocked,
  removedEntries,
  writeFailure,
  type RemovedEntry,
  type SettingsKind,
} from './settings';

export { entryLocked, removedEntries, type RemovedEntry };

export type SecretFieldView = {
  set: boolean;
  label: string;
  title: string;
  locked?: boolean;
};

/** Build the `secrets` adapter prop for `SettingsKindPanel` with an explicit store mutation. */
export function buildSecretFields(
  secrets: readonly SecretInfo[] | null,
  opts: {
    noun: string;
    put: (name: string, value: string) => Promise<void>;
    afterStore: () => Promise<void>;
  },
) {
  return {
    names: (secrets ?? []).map((s) => s.name),
    state: (name: string): SecretFieldView | null => {
      const s = secrets?.find((x) => x.name === name);
      if (!s) return null;
      const v = secretState(s);
      return { set: v.set, label: v.label, title: v.title, locked: s.locked };
    },
    store: async (name: string, value: string): Promise<boolean> => {
      try {
        await opts.put(name, value);
        toasts.push('success', `Saved a new ${opts.noun} for ${name}`);
        await opts.afterStore();
        return true;
      } catch (e) {
        toasts.error(`Could not save the ${opts.noun} for ${name}`, e);
        return false;
      }
    },
  };
}

/**
 * Whether the server accepts changes of a server-wide kind, which `--lock-config`, a
 * configuration file and read-only mode refuse. Null when the server could not be asked. With
 * `fresh` it is asked again, whatever answer is cached.
 */
export async function kindWritable(kind: string, fresh = false): Promise<boolean | null> {
  try {
    const { capabilities } = await (fresh ? cachedServerInfo(0) : cachedServerInfo());
    return capabilities?.config?.serverSettings[kind]?.methods.PATCH?.writable === true;
  } catch {
    return null;
  }
}

/**
 * Run a settings write outside `SettingsKindPanel` with optimistic-ETag stale recovery.
 * The caller supplies the explicit mutation, post-save state update, and stale reloader.
 */
export async function runKindWrite(opts: {
  etag?: string;
  what: string;
  failed: string;
  staleTitle: string;
  mutate: (etag?: string) => Promise<SettingsKind>;
  onSaved: (next: SettingsKind) => void;
  onStale: () => Promise<void>;
}): Promise<boolean> {
  try {
    const next = await opts.mutate(opts.etag);
    opts.onSaved(next);
    toasts.push('success', opts.what);
    return true;
  } catch (e) {
    if (writeFailure(e).kind === 'stale') {
      await opts.onStale();
      toasts.push(
        'info',
        opts.staleTitle,
        'It now shows the latest version. Make your change again.',
      );
    } else toasts.error(opts.failed, e);
    return false;
  }
}
