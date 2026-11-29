/**
 * Pure mapping helpers for the audio telemetry graph: dB ↔ y pixel and
 * time ↔ x pixel. All coordinates are CSS pixels.
 */

/** Visible dB range of the graph. */
export const DB_MIN = -90;
export const DB_MAX = 0;

/** Vertical scale: `maxDb` maps to `top`, `minDb` maps to `bottom`. */
export interface DbScale {
  minDb: number;
  maxDb: number;
  top: number;
  bottom: number;
}

export function clamp(v: number, lo: number, hi: number): number {
  return v < lo ? lo : v > hi ? hi : v;
}

/** Clamp a dB value into the scale's range. */
export function clampDb(db: number, scale: Pick<DbScale, "minDb" | "maxDb"> = { minDb: DB_MIN, maxDb: DB_MAX }): number {
  return clamp(db, scale.minDb, scale.maxDb);
}

/** dB → y (values outside the range are clamped to the plot edges). */
export function dbToY(db: number, s: DbScale): number {
  const span = s.maxDb - s.minDb;
  if (span <= 0) return s.bottom;
  const ratio = (clampDb(db, s) - s.minDb) / span;
  return s.bottom - ratio * (s.bottom - s.top);
}

/** y → dB (inverse of {@link dbToY}, clamped). */
export function yToDb(y: number, s: DbScale): number {
  const height = s.bottom - s.top;
  if (height <= 0) return s.minDb;
  const ratio = (s.bottom - clamp(y, s.top, s.bottom)) / height;
  return s.minDb + ratio * (s.maxDb - s.minDb);
}

/** Grid line values from `maxDb` down to `minDb` every `step` dB. */
export function dbGridLines(s: Pick<DbScale, "minDb" | "maxDb">, step: number): number[] {
  if (step <= 0) return [];
  const out: number[] = [];
  const start = Math.floor(s.maxDb / step) * step;
  for (let v = start; v >= s.minDb - 1e-9; v -= step) out.push(Math.round(v * 1000) / 1000);
  return out;
}

/** Horizontal scale: the newest instant `now` maps to `right`, `now - windowMs` to `left`. */
export interface TimeScale {
  now: number;
  windowMs: number;
  left: number;
  right: number;
}

/** Timestamp (ms) → x. Not clamped, so callers can cull off-screen points. */
export function timeToX(t: number, s: TimeScale): number {
  if (s.windowMs <= 0) return s.right;
  return s.right - ((s.now - t) / s.windowMs) * (s.right - s.left);
}

/** x → timestamp (ms). */
export function xToTime(x: number, s: TimeScale): number {
  const width = s.right - s.left;
  if (width <= 0) return s.now;
  return s.now - ((s.right - x) / width) * s.windowMs;
}

/** Round to `decimals` and format with a leading sign for dB readouts. */
export function formatDb(db: number | null | undefined, decimals = 1): string {
  if (db === null || db === undefined || !Number.isFinite(db)) return "—";
  return `${db.toFixed(decimals)} dB`;
}
