// The live Ask thread's state (ask-thread.svelte.ts): a sign-in as someone else never
// shows the last person's thread, Show rows reruns on the turn's branch and falls back to
// the head only for a state the server no longer keeps, and a Query page state that does
// not parse asks nothing.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as api from './api';
import * as askApi from './ask-api';
import { askThread } from './ask-thread.svelte';
import type { ThreadTurn } from './ask-thread';
import { reasoningPref } from './reasoning-pref.svelte';

class MemoryStorage {
  #m = new Map<string, string>();
  getItem(k: string) {
    return this.#m.get(k) ?? null;
  }
  setItem(k: string, v: string) {
    this.#m.set(k, v);
  }
  removeItem(k: string) {
    this.#m.delete(k);
  }
  clear() {
    this.#m.clear();
  }
  entries() {
    return [...this.#m.entries()];
  }
}

const turn = (over: Partial<ThreadTurn> = {}): ThreadTurn => ({
  key: 'k',
  question: 'Who is on payments?',
  status: 'stored',
  trail: [],
  result: { query: 'SELECT * { ?s ?p ?o }', commit: 4 },
  ...over,
});

beforeEach(() => {
  vi.stubGlobal('sessionStorage', new MemoryStorage());
  vi.stubGlobal('localStorage', new MemoryStorage());
  vi.spyOn(askApi, 'assistantSettings').mockResolvedValue(null as never);
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('the live thread', () => {
  it('keeps each person their own thread on the same dataset', async () => {
    await askThread.setDataset('org', 'alice');
    askThread.newThread();
    askThread.thread = { id: 't1', turns: [turn()] };
    askThread.draft = 'half a question';
    // Bob signs in on the same dataset: nothing of Alice's stays on screen
    await askThread.setDataset('org', 'bob');
    expect(askThread.thread.turns).toEqual([]);
    expect(askThread.draft).toBe('');
    // and the tab's storage keeps a thread per person
    const keys = Object.keys(
      Object.fromEntries((sessionStorage as unknown as MemoryStorage).entries()),
    );
    expect(keys).toEqual(['sparkles.askThread:["alice","org"]']);
  });

  it('keeps names with dots apart', async () => {
    await askThread.setDataset('org', 'alice.team');
    askThread.newThread();
    askThread.thread = { id: 't1', turns: [turn()] };
    askThread.newThread();
    await askThread.setDataset('team.org', 'alice');
    const keys = (sessionStorage as unknown as MemoryStorage).entries().map(([k]) => k);
    expect(new Set(keys).size).toBe(keys.length);
    expect(keys).toContain('sparkles.askThread:["alice.team","org"]');
  });

  it('drops a response that comes back after another person signs in', async () => {
    await askThread.setDataset('org', 'alice');
    let release: (v: askApi.AskRecord[]) => void = () => {};
    vi.spyOn(askApi, 'askHistory').mockReturnValueOnce(
      new Promise<askApi.AskRecord[]>((r) => (release = r)),
    );
    const pending = askThread.reopen('t1');
    await askThread.setDataset('org', 'bob');
    release([
      {
        id: 't1',
        thread: 't1',
        principal: 'alice',
        at: '2026-11-03T10:00:00Z',
        question: "Alice's question",
        query: 'SELECT * {}',
        result: 'answered',
        outcome: 'none',
      } as askApi.AskRecord,
    ]);
    await pending;
    expect(askThread.thread.turns).toEqual([]);
  });

  it("asks on the page's branch and state without a chosen resource", async () => {
    await askThread.setDataset('org', 'alice');
    askThread.newThread();
    askThread.pageContext = null;
    askThread.pageTarget = { branch: 'dev', at: 'commit:3' };
    const stream = vi.spyOn(askApi, 'askStream').mockResolvedValue(undefined as never);
    await askThread.ask('What is here?');
    expect(stream.mock.calls[0][1]).toMatchObject({ branch: 'dev', at: 'commit:3' });
    expect(askThread.thread.turns[0]).toMatchObject({ branch: 'dev', readAt: 'commit:3' });
    askThread.pageTarget = null;
  });

  it('asks with the shared reasoning mode, and a retry keeps the mode of its turn', async () => {
    await askThread.setDataset('org', 'alice');
    askThread.newThread();
    askThread.pageTarget = null;
    const stream = vi.spyOn(askApi, 'askStream').mockResolvedValue(undefined as never);
    try {
      await askThread.ask('Who is here?');
      expect(stream.mock.calls[0][1]).not.toHaveProperty('reasoning');
      reasoningPref.mode = 'demand';
      reasoningPref.profile = 'owl-rl';
      await askThread.ask('Who is a person?');
      expect(stream.mock.calls[1][1]).toMatchObject({
        reasoning: 'demand',
        reasoningProfile: 'owl-rl',
      });
      expect(askThread.thread.turns[1]).toMatchObject({
        reasoning: 'demand',
        reasoningProfile: 'owl-rl',
      });
      reasoningPref.mode = 'false';
      await askThread.ask('Who is a person?', { retry: askThread.thread.turns[1] });
      expect(stream.mock.calls[2][1]).toMatchObject({
        reasoning: 'demand',
        reasoningProfile: 'owl-rl',
      });
      await askThread.ask('Who is asserted?');
      expect(stream.mock.calls[3][1]).toMatchObject({ reasoning: false });
      expect(stream.mock.calls[3][1]).not.toHaveProperty('reasoningProfile');
    } finally {
      reasoningPref.mode = '';
      reasoningPref.profile = '';
    }
  });

  it('reruns on the branch the turn read, and falls back only when the state is gone', async () => {
    await askThread.setDataset('org', 'alice');
    const q = vi.spyOn(api, 'query');
    q.mockResolvedValueOnce({ results: { vars: [], rows: [] } } as never);
    askThread.thread = { turns: [turn({ branch: 'dev' }), turn({ key: 'next' })] };
    const [t, next] = askThread.thread.turns;
    await askThread.rerun(turn());
    expect(q).not.toHaveBeenCalled();
    expect(await askThread.rerun(t)).toBeNull();
    expect(q.mock.calls[0][0]).toBe('org@dev');
    expect(q.mock.calls[0][2]).toMatchObject({ at: 'commit:4' });

    q.mockRejectedValueOnce(new api.ApiError(410, 'gone', { code: 'history-gone' }));
    q.mockResolvedValueOnce({ results: { vars: [], rows: [] } } as never);
    expect(await askThread.rerun(next)).toMatch(/no longer kept/);
    expect(q.mock.calls[2][2]).not.toHaveProperty('at');

    q.mockRejectedValueOnce(new api.ApiError(504, 'timeout', { code: 'timeout' }));
    await expect(askThread.rerun(next)).rejects.toThrow('timeout');
    expect(q).toHaveBeenCalledTimes(4);
  });

  it('asks nothing when the Query page state does not parse', async () => {
    await askThread.setDataset('org', 'alice');
    askThread.newThread();
    const stream = vi.spyOn(askApi, 'askStream');
    const detach = askThread.attach({ extras: () => null, begin: () => null, open: () => {} });
    await askThread.ask('Who is on payments?');
    detach();
    expect(stream).not.toHaveBeenCalled();
    expect(askThread.thread.turns).toEqual([]);
  });
});

describe('thread ownership', () => {
  it('discards a delayed success or failure after a different thread opens', async () => {
    await askThread.setDataset('org', 'owner');
    const slow = Promise.withResolvers<askApi.AskRecord[]>();
    vi.spyOn(askApi, 'askHistory').mockReturnValueOnce(slow.promise).mockResolvedValue([]);
    const first = askThread.reopen('first');
    await askThread.reopen('second');
    slow.reject(new Error('late error'));
    await first;
    expect(askThread.thread.id).toBe('second');
  });
  it('never attaches a late thread id to a replacement thread', async () => {
    await askThread.setDataset('org', 'owner');
    askThread.newThread();
    const gate = Promise.withResolvers<void>();
    vi.spyOn(askApi, 'askStream').mockImplementation(async (_, __, on) => {
      await gate.promise;
      on({ event: 'usage', data: { threadId: 'old' } });
    });
    const pending = askThread.ask('late');
    askThread.newThread();
    gate.resolve();
    await pending;
    expect(askThread.thread).toEqual({ turns: [] });
  });
  it('retries the original branch, revision, run mode and context despite a different editor scope', async () => {
    await askThread.setDataset('org', 'owner');
    askThread.thread = {
      turns: [
        turn({ branch: 'dev', run: false, context: [{ question: 'original', query: 'ASK {}' }] }),
      ],
    };
    const stream = vi.spyOn(askApi, 'askStream').mockResolvedValue(undefined);
    const detach = askThread.attach({
      extras: () => ({ branch: 'other', at: 'commit:9' }),
      begin: () => null,
      open: () => {},
    });
    try {
      await askThread.ask('retry', { retry: askThread.thread.turns[0] });
      expect(stream.mock.calls[0][1]).toMatchObject({
        branch: 'dev',
        at: 'commit:4',
        run: false,
        context: [{ question: 'original', query: 'ASK {}' }],
      });
    } finally {
      detach();
    }
  });
  it('stops a delete sequence when the principal changes', async () => {
    await askThread.setDataset('org', 'alice');
    askThread.thread = { id: 'x', turns: [] };
    vi.spyOn(askApi, 'askHistory').mockResolvedValue(
      ['a', 'b'].map((id) => ({ thread: 'x', id }) as askApi.AskRecord),
    );
    const gate = Promise.withResolvers<void>();
    const del = vi.spyOn(askApi, 'deleteAsk').mockReturnValue(gate.promise);
    const pending = askThread.deleteThread('x');
    await Promise.resolve();
    await askThread.setDataset('org', 'bob');
    gate.resolve();
    await pending;
    expect(del).toHaveBeenCalledTimes(1);
    expect(askThread.thread.turns).toHaveLength(0);
  });
});
