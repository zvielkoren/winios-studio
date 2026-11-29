/**
 * Tiny observable store. Subscribers are notified at most once per animation
 * frame no matter how many events were applied, which keeps DOM work bounded
 * under event storms.
 */

export type Listener<S> = (state: S, prev: S) => void;

export class Store<S> {
  private state: S;
  private notified: S;
  private readonly listeners = new Set<Listener<S>>();
  private scheduled = false;
  private readonly schedule: (cb: () => void) => void;

  constructor(initial: S, schedule?: (cb: () => void) => void) {
    this.state = initial;
    this.notified = initial;
    this.schedule =
      schedule ??
      ((cb) => {
        if (typeof requestAnimationFrame === "function") requestAnimationFrame(() => cb());
        else setTimeout(cb, 16);
      });
  }

  get(): S {
    return this.state;
  }

  /** Replace the state via an updater; listeners run on the next frame. */
  update(fn: (s: S) => S): void {
    const next = fn(this.state);
    if (next === this.state) return;
    this.state = next;
    if (!this.scheduled) {
      this.scheduled = true;
      this.schedule(() => this.flush());
    }
  }

  /** Notify listeners synchronously (used by tests and the first render). */
  flush(): void {
    this.scheduled = false;
    const prev = this.notified;
    const cur = this.state;
    if (prev === cur) return;
    this.notified = cur;
    for (const l of this.listeners) l(cur, prev);
  }

  /** Subscribe; the listener is invoked immediately with the current state. */
  subscribe(listener: Listener<S>): () => void {
    this.listeners.add(listener);
    listener(this.state, this.state);
    return () => this.listeners.delete(listener);
  }
}
