/**
 * Bounded in-memory syslog store with an incrementally maintained filtered
 * view. Designed for 50k+ entries at hundreds of lines per second:
 *
 * * appends are O(1) amortized (the filter is tested once per new entry),
 * * eviction happens in chunks (10 % over capacity) to keep `splice` rare,
 * * the view holds absolute indices so eviction only trims its prefix.
 */

import type { LogLevel, SyslogEntry } from "../types";
import { LOG_LEVELS } from "../types";
import { entryMatches, type ViewFilter } from "./log-filter";

export class LogStore {
  private capacity: number;
  private entries: SyslogEntry[] = [];
  /** Absolute index of `entries[0]`. */
  private base = 0;
  /** Absolute indices of entries that pass the current filter. */
  private view: number[] = [];
  private filter: ViewFilter = { levels: new Set<LogLevel>(LOG_LEVELS), search: null };
  private readonly levelCounts = new Map<LogLevel, number>();
  /** Total number of entries ever appended (monotonic). */
  totalReceived = 0;

  constructor(capacity = 50_000) {
    this.capacity = Math.max(1, capacity);
  }

  /** Number of entries retained. */
  get size(): number {
    return this.entries.length;
  }

  /** Number of entries visible under the current filter. */
  get visibleCount(): number {
    return this.view.length;
  }

  /** Change the retention capacity (applied on the next append / immediately if smaller). */
  setCapacity(capacity: number): void {
    this.capacity = Math.max(1, capacity);
    this.trim(true);
  }

  /** Append a batch of entries. Returns how many of them are visible. */
  append(batch: readonly SyslogEntry[]): number {
    let visible = 0;
    for (const e of batch) {
      const abs = this.base + this.entries.length;
      this.entries.push(e);
      this.levelCounts.set(e.level, (this.levelCounts.get(e.level) ?? 0) + 1);
      if (entryMatches(e, this.filter)) {
        this.view.push(abs);
        visible++;
      }
    }
    this.totalReceived += batch.length;
    this.trim(false);
    return visible;
  }

  private trim(exact: boolean): void {
    const limit = exact ? this.capacity : Math.ceil(this.capacity * 1.1);
    if (this.entries.length <= limit) return;
    const drop = this.entries.length - this.capacity;
    for (let i = 0; i < drop; i++) {
      const e = this.entries[i];
      if (e) this.levelCounts.set(e.level, Math.max(0, (this.levelCounts.get(e.level) ?? 1) - 1));
    }
    this.entries.splice(0, drop);
    this.base += drop;
    // View is sorted ascending: drop the evicted prefix.
    let cut = 0;
    let lo = 0;
    let hi = this.view.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if ((this.view[mid] ?? 0) < this.base) lo = mid + 1;
      else hi = mid;
    }
    cut = lo;
    if (cut > 0) this.view.splice(0, cut);
  }

  /** Replace the filter and rebuild the view. */
  setFilter(filter: ViewFilter): void {
    this.filter = filter;
    const view: number[] = [];
    for (let i = 0; i < this.entries.length; i++) {
      const e = this.entries[i];
      if (e && entryMatches(e, filter)) view.push(this.base + i);
    }
    this.view = view;
  }

  getFilter(): ViewFilter {
    return this.filter;
  }

  /** The `i`-th visible entry. */
  visibleAt(i: number): SyslogEntry | undefined {
    const abs = this.view[i];
    if (abs === undefined) return undefined;
    return this.entries[abs - this.base];
  }

  /** Visible entries in `[start, end)`. */
  visibleRange(start: number, end: number): SyslogEntry[] {
    const out: SyslogEntry[] = [];
    const s = Math.max(0, start);
    const e = Math.min(this.view.length, end);
    for (let i = s; i < e; i++) {
      const entry = this.visibleAt(i);
      if (entry) out.push(entry);
    }
    return out;
  }

  /** Every visible entry (for export). */
  visibleEntries(): SyslogEntry[] {
    return this.visibleRange(0, this.view.length);
  }

  /** Every retained entry. */
  allEntries(): readonly SyslogEntry[] {
    return this.entries;
  }

  /** Retained entries per level. */
  countByLevel(level: LogLevel): number {
    return this.levelCounts.get(level) ?? 0;
  }

  /** Whether the current filter hides anything. */
  isFiltered(): boolean {
    return this.filter.search !== null || this.filter.levels.size < LOG_LEVELS.length;
  }

  clear(): void {
    this.base += this.entries.length;
    this.entries = [];
    this.view = [];
    this.levelCounts.clear();
  }
}
