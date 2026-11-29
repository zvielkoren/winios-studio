/**
 * Letterbox-aware coordinate mapping between the mirror canvas (CSS pixels) and
 * the device screen (points), plus mouse → touch gesture classification.
 */

import type { ScreenSize, TouchGesture } from "../types";

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

/**
 * Largest rect with the content's aspect ratio that fits (centered) in the
 * container — i.e. CSS `object-fit: contain`.
 */
export function fitContain(container: Rect, contentW: number, contentH: number): Rect {
  if (contentW <= 0 || contentH <= 0 || container.width <= 0 || container.height <= 0) {
    return { x: container.x, y: container.y, width: 0, height: 0 };
  }
  const scale = Math.min(container.width / contentW, container.height / contentH);
  const width = contentW * scale;
  const height = contentH * scale;
  return {
    x: container.x + (container.width - width) / 2,
    y: container.y + (container.height - height) / 2,
    width,
    height,
  };
}

/**
 * Map a point in container coordinates to normalized content coordinates
 * (`0..1`). Returns `null` when the point falls into the letterbox bars.
 */
export function toNormalized(px: number, py: number, content: Rect): { u: number; v: number } | null {
  if (content.width <= 0 || content.height <= 0) return null;
  const u = (px - content.x) / content.width;
  const v = (py - content.y) / content.height;
  if (u < 0 || u > 1 || v < 0 || v > 1) return null;
  return { u, v };
}

/** Same as {@link toNormalized} but clamps into the content instead of rejecting. */
export function toNormalizedClamped(px: number, py: number, content: Rect): { u: number; v: number } {
  if (content.width <= 0 || content.height <= 0) return { u: 0, v: 0 };
  const u = Math.min(1, Math.max(0, (px - content.x) / content.width));
  const v = Math.min(1, Math.max(0, (py - content.y) / content.height));
  return { u, v };
}

/** Typical iPhone backing-store scale used when WDA cannot report the point size. */
export const DEFAULT_PIXELS_PER_POINT = 3;

/**
 * Resolve the device screen size in points: prefer the WDA-reported size
 * (rotated to match the frame orientation), else derive it from the frame.
 */
export function resolveScreenPoints(
  frameW: number,
  frameH: number,
  reported: ScreenSize | null,
): ScreenSize {
  if (reported && reported.width > 0 && reported.height > 0) {
    const frameLandscape = frameW > frameH;
    const reportedLandscape = reported.width > reported.height;
    return frameLandscape === reportedLandscape
      ? reported
      : { width: reported.height, height: reported.width };
  }
  return {
    width: frameW / DEFAULT_PIXELS_PER_POINT,
    height: frameH / DEFAULT_PIXELS_PER_POINT,
  };
}

/** Normalized content coordinates → device points (rounded to 0.1 pt). */
export function toDevicePoints(n: { u: number; v: number }, screen: ScreenSize): { x: number; y: number } {
  return {
    x: Math.round(n.u * screen.width * 10) / 10,
    y: Math.round(n.v * screen.height * 10) / 10,
  };
}

/** A pointer sample in container CSS pixels with a timestamp (ms). */
export interface PointerSample {
  x: number;
  y: number;
  t: number;
}

export interface GestureThresholds {
  /** Movement (CSS px) beyond which a press becomes a swipe. */
  moveTolerancePx: number;
  /** Hold duration (ms) beyond which a stationary press becomes a long-press. */
  longPressMs: number;
  /** Clamp for swipe / long-press durations sent to the device. */
  minDurationMs: number;
  maxDurationMs: number;
}

export const DEFAULT_GESTURE_THRESHOLDS: GestureThresholds = {
  moveTolerancePx: 8,
  longPressMs: 500,
  minDurationMs: 50,
  maxDurationMs: 3000,
};

/**
 * Classify a press/release pair into a device gesture.
 * click = tap, drag = swipe, hold = long-press. Returns `null` when the press
 * started outside the video content.
 */
export function classifyGesture(
  down: PointerSample,
  up: PointerSample,
  content: Rect,
  screen: ScreenSize,
  thresholds: GestureThresholds = DEFAULT_GESTURE_THRESHOLDS,
): TouchGesture | null {
  const start = toNormalized(down.x, down.y, content);
  if (!start) return null;
  const elapsed = Math.max(0, up.t - down.t);
  const duration = Math.round(
    Math.min(thresholds.maxDurationMs, Math.max(thresholds.minDurationMs, elapsed)),
  );
  const moved = Math.hypot(up.x - down.x, up.y - down.y);
  const from = toDevicePoints(start, screen);
  if (moved > thresholds.moveTolerancePx) {
    const to = toDevicePoints(toNormalizedClamped(up.x, up.y, content), screen);
    return { kind: "swipe", fromX: from.x, fromY: from.y, toX: to.x, toY: to.y, durationMs: duration };
  }
  if (elapsed >= thresholds.longPressMs) {
    return { kind: "longPress", x: from.x, y: from.y, durationMs: duration };
  }
  return { kind: "tap", x: from.x, y: from.y };
}
