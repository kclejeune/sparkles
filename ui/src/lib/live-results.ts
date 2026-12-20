import type { Term } from './api';

type Row = { values: (Term | null)[]; count?: number; position?: number };
export type Frame = {
  id: string;
  event: 'snapshot' | 'reset' | 'diff' | 'error';
  data: {
    commit: number;
    from?: number;
    vars?: string[];
    rows?: Row[];
    added?: Row[];
    removed?: Row[];
    more?: boolean;
    value?: boolean;
    error?: string;
  };
};

/** A snapshot can span frames. Publish only the last page or an entire diff. */
export class LiveResults {
  vars: string[] = [];
  commit?: number;
  value?: boolean;
  private loading = false;
  private rows = new Map<string, Row>();
  private ordered: Row[] = [];
  private checkSize() {
    if (this.rows.size + this.ordered.length > 50000)
      throw Error('Live preview exceeds 50,000 rows. Narrow the query.');
  }
  private change(row: Row, sign: number) {
    const key = JSON.stringify(row.values);
    const count = (this.rows.get(key)?.count ?? 0) + sign * (row.count ?? 1);
    if (count < 0 || !Number.isSafeInteger(count)) throw Error('Invalid live row count.');
    if (count) this.rows.set(key, { ...row, count });
    else this.rows.delete(key);
  }
  apply({ event, data }: Frame) {
    if (event === 'error') throw Error(data.error || 'Live query failed.');
    if (event !== 'diff') {
      if (!this.loading) {
        this.rows.clear();
        this.ordered = [];
        this.vars = data.vars ?? [];
      }
      for (const row of data.rows ?? []) {
        if (row.position != null) this.ordered.push(row);
        else this.change(row, 1);
        this.checkSize();
      }
      this.loading = !!data.more;
      if (this.loading) return null;
    } else {
      if (this.loading || data.from !== this.commit)
        throw Error('Live results are out of sync. Start again.');
      const removed = new Set<number>();
      for (const row of data.removed ?? []) {
        if (row.position != null) removed.add(row.position);
        else this.change(row, -1);
      }
      const added = new Map<number, Row>();
      for (const row of data.added ?? []) {
        if (row.position != null) added.set(row.position, row);
        else this.change(row, 1);
      }
      if (removed.size || added.size) {
        const rest = this.ordered.filter((_, i) => !removed.has(i));
        let next = 0;
        this.ordered = Array.from(
          { length: rest.length + added.size },
          (_, i) => added.get(i) ?? rest[next++],
        );
      }
      this.checkSize();
    }
    this.commit = data.commit;
    this.value = data.value;
    const sample: Row[] = [];
    for (const row of this.ordered.length ? this.ordered : this.rows.values()) {
      if (sample.length === 100) break;
      sample.push(row);
    }
    return {
      vars: this.vars,
      commit: this.commit,
      value: this.value,
      sample,
      size: this.ordered.length + this.rows.size,
    };
  }
}
