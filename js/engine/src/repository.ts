import {
  nativeError,
  InvalidInputError,
  QueryTimeoutError,
  ownOptions,
  type OperationOptions,
} from '@sparkles-rdf/common';
import { native, type NativeRepository } from './native.js';
import { adminResult, type Configuration } from './admin.js';
import { makeProgress } from './options.js';

export class Repository {
  private closed = false;
  private operations = new Set<Promise<unknown>>();
  private tokens = new Set<any>();
  private closePromise?: Promise<void>;
  private constructor(private handle: NativeRepository) {}
  /** @internal */ static fromNative(handle: NativeRepository) {
    return new Repository(handle);
  }
  static async open(config: Configuration, options: { init?: boolean } = {}) {
    try {
      return new Repository(
        await native.NativeRepository.open(JSON.stringify(config), options.init ?? true),
      );
    } catch (e) {
      throw nativeError(e);
    }
  }
  /** @internal */ nativeHandle() {
    if (this.closed) throw new InvalidInputError('Repository is closed');
    return this.handle;
  }
  private call<T>(
    op: string,
    args: Configuration = {},
    options: OperationOptions = {},
  ): Promise<T> {
    const task = this.callInner<T>(op, args, options);
    this.operations.add(task);
    void task.finally(() => this.operations.delete(task)).catch(() => {});
    return task;
  }
  private async callInner<T>(
    op: string,
    args: Configuration = {},
    options: OperationOptions = {},
  ): Promise<T> {
    const handle = this.nativeHandle();
    // The caller may change its object before the operation ends.
    const { signal, timeout } = options;
    signal?.throwIfAborted();
    const token = new native.Cancellation();
    this.tokens.add(token);
    const abort = () => token.cancel();
    signal?.addEventListener('abort', abort, { once: true });
    let timedOut = false;
    const timer =
      timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, timeout);
    try {
      const value = await handle.admin(op, JSON.stringify(args), token);
      signal?.throwIfAborted();
      if (timedOut) throw new QueryTimeoutError();
      if (this.closed) throw new InvalidInputError('Repository is closed');
      return adminResult(JSON.parse(value));
    } catch (e) {
      if (signal?.aborted) throw signal.reason;
      if (timedOut) throw new QueryTimeoutError();
      throw nativeError(e);
    } finally {
      this.tokens.delete(token);
      if (timer) clearTimeout(timer);
      signal?.removeEventListener('abort', abort);
    }
  }
  list(options: OperationOptions & { dataset?: string; before?: string; limit?: number } = {}) {
    const own = ownOptions(options, ['signal', 'timeout', 'dataset', 'before', 'limit']);
    return this.call<Configuration[]>('list', { ...own }, own);
  }
  stats(o?: OperationOptions) {
    return this.call<Configuration>('stats', {}, o);
  }
  test(o?: OperationOptions) {
    return this.call<Configuration>('test', {}, o);
  }
  verify(names: string[], o?: OperationOptions) {
    return this.call<Configuration>('verify', { names }, o);
  }
  gc(options: OperationOptions & { dryRun?: boolean } = {}) {
    const own = ownOptions(options, ['signal', 'timeout', 'dryRun']);
    return this.call<Configuration>('gc', { ...own }, own);
  }
  locks(o?: OperationOptions) {
    return this.call<Configuration[]>('locks', {}, o);
  }
  breakLock(id: string, o?: OperationOptions) {
    return this.call<boolean>('breakLock', { id }, o);
  }
  restoreToDir(name: string, path: string, o?: OperationOptions) {
    return this.call<Configuration>('restoreToDir', { name, path }, o);
  }
  close() {
    return (this.closePromise ??= (async () => {
      this.closed = true;
      for (const token of this.tokens) token.cancel();
      await Promise.allSettled([...this.operations]);
      this.handle.close();
    })());
  }
  async [Symbol.asyncDispose]() {
    await this.close();
  }
}
