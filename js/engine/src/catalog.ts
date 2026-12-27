import {
  nativeError,
  InvalidInputError,
  QueryTimeoutError,
  UnsupportedError,
  snapshotDefaults,
  ownOptions,
  supportedOptions,
  updateKeys,
  type OperationOptions,
  type UpdateOptions,
  type QueryDefaults,
} from '@sparkles-rdf/common';
import { native, type NativeCatalog, type NativeReservationHandle } from './native.js';
import { adminResult, type Configuration } from './admin.js';
import { policyResult, type BackupPolicy, type PolicyRun, type RetentionReport } from './policy.js';
import {
  datasetWire,
  makeProgress,
  cloneJobs,
  wireOptions,
  type DatasetOptions,
} from './options.js';
import { Dataset } from './dataset.js';
import { Repository } from './repository.js';

export interface CatalogDatasetInfo {
  name: string;
  id: string;
  kind: 'persistent' | 'mem';
  path: string | null;
  attached: boolean;
  reservedBy: string | null;
}
/** A name claim; close releases it, including when its catalog closes. */
export class CatalogReservation {
  private closed = false;
  /** @internal */ constructor(
    private handle: NativeReservationHandle,
    public readonly name: string,
    private release: () => void,
  ) {}
  close() {
    if (!this.closed) {
      this.closed = true;
      this.handle.close();
      this.release();
    }
  }
  async [Symbol.asyncDispose]() {
    this.close();
  }
}
export class Catalog {
  private closed = false;
  private tokens = new Set<any>();
  private repositoriesOwned = new Set<Repository>();
  private reservations = new Set<CatalogReservation>();
  private datasets = new Set<Dataset>();
  private operations = new Set<Promise<unknown>>();
  private closePromise?: Promise<void>;
  private constructor(
    private handle: NativeCatalog,
    public readonly path: string | null,
    private options: DatasetOptions,
  ) {
    this.options = { ...options, queryDefaults: snapshotDefaults(options.queryDefaults) };
  }
  static memory(options: DatasetOptions = {}) {
    return new Catalog(native.NativeCatalog.memory(datasetWire(options)), null, options);
  }
  static async open(path: string, options: DatasetOptions = {}) {
    options = { ...options, queryDefaults: snapshotDefaults(options.queryDefaults) };
    try {
      return new Catalog(
        await native.NativeCatalog.open(path, datasetWire(options)),
        path,
        options,
      );
    } catch (e) {
      throw nativeError(e);
    }
  }
  private check() {
    if (this.closed) throw new InvalidInputError('Catalog is closed');
  }
  private dataset(op: string, args: Configuration) {
    this.check();
    const task = (async () => {
      try {
        const handle = await this.handle.dataset(op, JSON.stringify(args));
        if (!handle) return null;
        if (this.closed) {
          handle.close();
          throw new InvalidInputError('Catalog is closed');
        }
        const ds = Dataset.fromNative(handle, null, this.options);
        this.datasets.add(ds);
        return ds;
      } catch (e) {
        throw nativeError(e);
      }
    })();
    this.operations.add(task);
    void task.finally(() => this.operations.delete(task)).catch(() => {});
    return task;
  }
  private track<T>(task: Promise<T>) {
    this.operations.add(task);
    void task.finally(() => this.operations.delete(task)).catch(() => {});
    return task;
  }
  private admin<T>(op: string, args: Configuration = {}): Promise<T> {
    this.check();
    return this.track(
      (async () => {
        try {
          return JSON.parse(await this.handle.admin(op, JSON.stringify(args)));
        } catch (e) {
          throw nativeError(e);
        }
      })(),
    );
  }
  list() {
    return this.admin<CatalogDatasetInfo[]>('list');
  }
  /** Collect legacy catalog backup-file paths without reading their contents. */
  backupFiles() {
    return this.admin<{ name: string; path: string }[]>('backupFiles');
  }
  reserve(name: string, kind: 'clone' | 'restore', holder: string): Promise<CatalogReservation> {
    this.check();
    return this.track(
      (async () => {
        let handle: NativeReservationHandle;
        try {
          handle = await this.handle.reserve(name, kind, holder);
        } catch (e) {
          throw nativeError(e);
        }
        if (this.closed) {
          handle.close();
          throw new InvalidInputError('Catalog is closed');
        }
        const reservation = new CatalogReservation(handle, name, () =>
          this.reservations.delete(reservation),
        );
        this.reservations.add(reservation);
        return reservation;
      })(),
    );
  }
  /** Offline retention is a blocking repository operation; dryRun defaults true. */
  applyRetention(
    policy: BackupPolicy,
    options: { dryRun?: boolean } = {},
  ): Promise<RetentionReport> {
    this.check();
    for (const key of Object.keys(options))
      if (key !== 'dryRun') throw new UnsupportedError(`Retention does not support ${key}`);
    return this.track(
      (async () => {
        try {
          return policyResult(
            JSON.parse(
              await this.handle.applyRetention(JSON.stringify(policy), options.dryRun ?? true),
            ),
          );
        } catch (e) {
          throw nativeError(e);
        }
      })(),
    );
  }
  /** Execute one manual policy run with cancellation and writer admission. */
  async runPolicy(policy: BackupPolicy, options: OperationOptions = {}): Promise<PolicyRun> {
    this.check();
    for (const key of Object.keys(options))
      if (key !== 'signal' && key !== 'timeout')
        throw new UnsupportedError(`Policy runs do not support ${key}`);
    // The caller may change its objects while the datasets are looked up.
    const { signal, timeout } = options;
    const patterns = Array.isArray(policy.datasets) ? [...policy.datasets] : policy.datasets;
    const wanted = JSON.stringify(policy);
    signal?.throwIfAborted();
    wireOptions({ timeout });
    const started = Date.now();
    // Reject same-family transaction owners before capture waits on its writer.
    for (const info of await this.list())
      if (
        (patterns ?? ['*']).some((p) =>
          new RegExp(
            '^' +
              p
                .split('*')
                .map((s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
                .join('.*') +
              '$',
          ).test(info.name),
        )
      )
        await this.checkFamily(info.name);
    this.check();
    signal?.throwIfAborted();
    const remaining = timeout === undefined ? undefined : timeout - (Date.now() - started);
    if (remaining !== undefined && remaining <= 0) throw new QueryTimeoutError();
    const wire = wireOptions({ timeout: remaining });
    const token = new native.Cancellation();
    this.tokens.add(token);
    let timedOut = false;
    const abort = () => token.cancel();
    signal?.addEventListener('abort', abort, { once: true });
    const timer =
      remaining === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, remaining);
    const progress = makeProgress();
    return this.track(
      (async () => {
        try {
          return policyResult(
            JSON.parse(await this.handle.runPolicy(wanted, wire, token, progress.callback)),
          );
        } catch (e) {
          if (signal?.aborted) throw signal.reason;
          if (timedOut) throw new QueryTimeoutError();
          throw nativeError(e);
        } finally {
          progress.stop();
          this.tokens.delete(token);
          if (timer) clearTimeout(timer);
          signal?.removeEventListener('abort', abort);
        }
      })(),
    );
  }
  info(name: string) {
    return this.admin<CatalogDatasetInfo | null>('info', { name });
  }
  get(name: string) {
    return this.dataset('get', { name });
  }
  getById(id: string) {
    return this.dataset('getById', { name: id });
  }
  static async inspect(path: string): Promise<CatalogDatasetInfo[]> {
    try {
      return JSON.parse(await native.NativeCatalog.inspect(path));
    } catch (e) {
      throw nativeError(e);
    }
  }
  async create(name: string, options: { kind?: 'persistent' | 'mem' } = {}) {
    return (await this.dataset('create', { name, ...options }))!;
  }
  async attach(name: string, path?: string) {
    return (await this.dataset('attach', { name, path }))!;
  }
  private async checkFamily(name: string) {
    const ds = await this.get(name);
    try {
      ds?.check(true);
    } finally {
      await ds?.close();
    }
  }
  async rename(name: string, to: string) {
    await this.checkFamily(name);
    return (await this.dataset('rename', { name, to }))!;
  }
  async delete(name: string) {
    await this.checkFamily(name);
    return this.admin<boolean>('delete', { name });
  }
  /**
   * Copy a dataset of the catalog under a new name. `jobs: true` also copies its job records
   * under new ids with their unfinished work paused, and `clonedJobs` of the clone counts
   * them.
   */
  async clone(source: string, name: string, options: OperationOptions & { jobs?: boolean } = {}) {
    const jobs = cloneJobs('Catalog clone', options);
    supportedOptions('Catalog clone', options, ['signal', 'timeout', 'onProgress', 'jobs']);
    // The caller may change its object while the source is looked up.
    const { signal, timeout, onProgress } = options;
    const captured: OperationOptions & { jobs: boolean } = { timeout, jobs };
    const wire = wireOptions(captured);
    // first, since it throws for a callback that is not a function
    const progress = makeProgress(onProgress);
    await this.checkFamily(source);
    this.check();
    signal?.throwIfAborted();
    const token = new native.Cancellation();
    this.tokens.add(token);
    let timedOut = false;
    const abort = () => token.cancel();
    signal?.addEventListener('abort', abort, { once: true });
    const timer =
      timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, timeout);
    return this.track(
      (async () => {
        try {
          const handle = await this.handle.cloneDataset(
            source,
            name,
            wire,
            token,
            progress.callback,
          );
          // the catalog holds the clone by now, so a late abort or timeout does not undo it
          if (this.closed) {
            await handle.close();
            throw new InvalidInputError('Catalog is closed');
          }
          const ds = Dataset.fromNative(handle, null, this.options);
          this.datasets.add(ds);
          return ds;
        } catch (e) {
          if (signal?.aborted) throw signal.reason;
          if (timedOut) throw new QueryTimeoutError();
          throw nativeError(e);
        } finally {
          progress.stop();
          this.tokens.delete(token);
          if (timer) clearTimeout(timer);
          signal?.removeEventListener('abort', abort);
        }
      })(),
    );
  }
  get repositories() {
    const cat = this;
    return {
      list: () => cat.admin<Configuration[]>('repositories.list'),
      get: (name: string) => cat.admin<Configuration>('repositories.get', { name }),
      add: (config: Configuration) => cat.admin<Configuration>('repositories.add', { config }),
      update: (name: string, config: Configuration) =>
        cat.admin<Configuration>('repositories.update', { name, config }),
      remove: (name: string) => cat.admin<boolean>('repositories.remove', { name }),
      /** Add immutable operator-defined entries to this catalog's shared registry. */
      withFixed: (entries: Configuration[]) =>
        cat.admin<Configuration[]>('repositories.withFixed', { entries }),
      async open(name: string) {
        cat.check();
        return cat.track(
          (async () => {
            try {
              const repo = Repository.fromNative(await cat.handle.repository(name));
              if (cat.closed) {
                await repo.close();
                throw new InvalidInputError('Catalog is closed');
              }
              cat.repositoriesOwned.add(repo);
              return repo;
            } catch (e) {
              throw nativeError(e);
            }
          })(),
        );
      },
    };
  }
  restore(repository: Repository, name: string, target: string, options: UpdateOptions = {}) {
    this.check();
    return this.track(this.restoreInner(repository, name, target, options));
  }
  private async restoreInner(
    repository: Repository,
    name: string,
    target: string,
    options: UpdateOptions,
  ) {
    options = ownOptions(options, [...updateKeys, 'onProgress']);
    if (options.dryRun || options.ifHead !== undefined)
      throw new UnsupportedError('Restore does not support dryRun or ifHead');
    this.check();
    // The caller may change its object before the restore ends.
    const { signal, timeout } = options;
    // before the signal and the timer, since it throws for a callback that is not a function
    const progress = makeProgress(options.onProgress);
    signal?.throwIfAborted();
    const cancel = new native.Cancellation();
    this.tokens.add(cancel);
    let timedOut = false;
    const abort = () => cancel.cancel();
    signal?.addEventListener('abort', abort, { once: true });
    const timer =
      timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, timeout);
    try {
      const handle = await this.handle.restore(
        repository.nativeHandle(),
        name,
        target,
        wireOptions(options),
        cancel,
        progress.callback,
      );
      // the catalog holds the dataset by now, so a late abort or timeout does not undo it
      if (this.closed) {
        await handle.close();
        throw new InvalidInputError('Catalog is closed');
      }
      const ds = Dataset.fromNative(handle, null, this.options);
      this.datasets.add(ds);
      return ds;
    } catch (e) {
      if (signal?.aborted) throw signal.reason;
      if (timedOut) throw new QueryTimeoutError();
      throw nativeError(e);
    } finally {
      progress.stop();
      this.tokens.delete(cancel);
      if (timer) clearTimeout(timer);
      signal?.removeEventListener('abort', abort);
    }
  }
  close() {
    return (this.closePromise ??= (async () => {
      this.closed = true;
      for (const reservation of this.reservations) reservation.close();
      this.reservations.clear();
      for (const token of this.tokens) token.cancel();
      await Promise.allSettled([...this.datasets].map((ds) => ds.close()));
      await Promise.allSettled([...this.operations]);
      await Promise.allSettled([...this.repositoriesOwned].map((repo) => repo.close()));
      this.repositoriesOwned.clear();
      await Promise.allSettled([...this.datasets].map((ds) => ds.close()));
      this.datasets.clear();
      this.handle.close();
    })());
  }
  async [Symbol.asyncDispose]() {
    await this.close();
  }
}
