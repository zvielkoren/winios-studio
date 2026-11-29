/**
 * Fixed-capacity numeric ring buffers backed by typed arrays. Used for the
 * audio graph (60 fps rendering of ~10 s of samples) and the CPU sparkline —
 * pushing never allocates.
 */

/** Single-channel ring buffer of `Float64` values. Index 0 is the oldest sample. */
export class RingBuffer {
  readonly capacity: number;
  private readonly data: Float64Array;
  private head = 0;
  private count = 0;

  constructor(capacity: number) {
    if (!Number.isInteger(capacity) || capacity <= 0) {
      throw new RangeError(`RingBuffer capacity must be a positive integer, got ${capacity}`);
    }
    this.capacity = capacity;
    this.data = new Float64Array(capacity);
  }

  /** Number of stored samples (≤ capacity). */
  get length(): number {
    return this.count;
  }

  /** Append a value, overwriting the oldest one when full. */
  push(value: number): void {
    this.data[this.head] = value;
    this.head = (this.head + 1) % this.capacity;
    if (this.count < this.capacity) this.count++;
  }

  /** Value at logical index `i` (0 = oldest). Negative indices count from the newest. */
  at(i: number): number {
    const idx = i < 0 ? this.count + i : i;
    if (idx < 0 || idx >= this.count) return Number.NaN;
    const start = (this.head - this.count + this.capacity) % this.capacity;
    return this.data[(start + idx) % this.capacity] ?? Number.NaN;
  }

  /** Newest value, or `NaN` when empty. */
  last(): number {
    return this.at(-1);
  }

  /** Remove every sample. */
  clear(): void {
    this.head = 0;
    this.count = 0;
  }

  /** Copy of the contents in chronological order. */
  toArray(): number[] {
    const out = new Array<number>(this.count);
    for (let i = 0; i < this.count; i++) out[i] = this.at(i);
    return out;
  }

  /** Min / max of the finite values, or `null` when there are none. */
  extent(): { min: number; max: number } | null {
    let min = Number.POSITIVE_INFINITY;
    let max = Number.NEGATIVE_INFINITY;
    for (let i = 0; i < this.count; i++) {
      const v = this.at(i);
      if (Number.isFinite(v)) {
        if (v < min) min = v;
        if (v > max) max = v;
      }
    }
    return Number.isFinite(min) ? { min, max } : null;
  }
}

/**
 * Multi-channel time series: one timestamp ring plus N value rings that are
 * always pushed together, so index `i` refers to the same sample everywhere.
 * Missing values are stored as `NaN`.
 */
export class SeriesRing<K extends string> {
  readonly capacity: number;
  readonly time: RingBuffer;
  private readonly channels: Record<K, RingBuffer>;

  constructor(capacity: number, keys: readonly K[]) {
    this.capacity = capacity;
    this.time = new RingBuffer(capacity);
    const channels = {} as Record<K, RingBuffer>;
    for (const k of keys) channels[k] = new RingBuffer(capacity);
    this.channels = channels;
  }

  get length(): number {
    return this.time.length;
  }

  /** Append one sample; absent channels are recorded as `NaN`. */
  push(t: number, values: Partial<Record<K, number | null | undefined>>): void {
    this.time.push(t);
    for (const key of Object.keys(this.channels) as K[]) {
      const v = values[key];
      this.channels[key].push(typeof v === "number" && Number.isFinite(v) ? v : Number.NaN);
    }
  }

  channel(key: K): RingBuffer {
    return this.channels[key];
  }

  /**
   * Index of the sample whose timestamp is closest to `t` (binary search; the
   * time axis is monotonic as long as callers push increasing timestamps).
   */
  nearestIndex(t: number): number {
    const n = this.time.length;
    if (n === 0) return -1;
    let lo = 0;
    let hi = n - 1;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (this.time.at(mid) < t) lo = mid + 1;
      else hi = mid;
    }
    if (lo > 0 && Math.abs(this.time.at(lo - 1) - t) <= Math.abs(this.time.at(lo) - t)) {
      return lo - 1;
    }
    return lo;
  }

  clear(): void {
    this.time.clear();
    for (const key of Object.keys(this.channels) as K[]) this.channels[key].clear();
  }
}
