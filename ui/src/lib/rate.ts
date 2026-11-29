/**
 * Sliding-window rate meter (events per second), used for the status bar's
 * syslog lines/s and mirror fps readouts.
 */
export class RateMeter {
  private readonly windowMs: number;
  private readonly buckets: Float64Array;
  private readonly bucketMs: number;
  private lastBucket = -1;

  constructor(windowMs = 2000, buckets = 20) {
    this.windowMs = windowMs;
    this.buckets = new Float64Array(buckets);
    this.bucketMs = windowMs / buckets;
  }

  private advance(now: number): number {
    const bucket = Math.floor(now / this.bucketMs);
    if (this.lastBucket < 0) {
      this.lastBucket = bucket;
    } else if (bucket > this.lastBucket) {
      const steps = Math.min(this.buckets.length, bucket - this.lastBucket);
      for (let i = 1; i <= steps; i++) {
        this.buckets[(this.lastBucket + i) % this.buckets.length] = 0;
      }
      this.lastBucket = bucket;
    }
    return bucket % this.buckets.length;
  }

  /** Record `count` events at time `now` (ms). */
  add(count: number, now: number): void {
    const idx = this.advance(now);
    this.buckets[idx] = (this.buckets[idx] ?? 0) + count;
  }

  /** Events per second over the window ending at `now`. */
  rate(now: number): number {
    this.advance(now);
    let sum = 0;
    for (const v of this.buckets) sum += v;
    return (sum * 1000) / this.windowMs;
  }

  reset(): void {
    this.buckets.fill(0);
    this.lastBucket = -1;
  }
}
