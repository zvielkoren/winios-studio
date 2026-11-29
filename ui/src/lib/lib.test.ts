import { describe, expect, it } from "vitest";

import type { AppEvent, BuildProgress, SyslogEntry } from "../types";
import { classifyGesture, fitContain, resolveScreenPoints, toNormalized } from "./coords";
import { formatBytes, formatDuration } from "./format";
import { base64ToBytes, bytesToBase64, codecFromAccessUnit, containsIdr, splitAnnexB } from "./h264";
import { compileSearch, entryMatches, formatLogLine, highlightSegments, rowTone } from "./log-filter";
import { LogStore } from "./log-store";
import { RateMeter } from "./rate";
import { initialState, reduce, reduceAll, stepStatus } from "./reducer";
import { RingBuffer, SeriesRing } from "./ring-buffer";
import { dbGridLines, dbToY, timeToX, xToTime, yToDb } from "./scale";
import { overallPercent } from "../components/actions-panel";

function entry(over: Partial<SyslogEntry> = {}): SyslogEntry {
  return {
    seq: 1,
    timestamp: "2026-11-28T10:00:00.000Z",
    deviceName: "iPhone",
    process: "Runner",
    subsystem: null,
    pid: 412,
    level: "notice",
    message: "Peak (dB): -12.4",
    ...over,
  };
}

describe("RingBuffer", () => {
  it("wraps and keeps chronological order", () => {
    const r = new RingBuffer(3);
    [1, 2, 3, 4, 5].forEach((v) => r.push(v));
    expect(r.length).toBe(3);
    expect(r.toArray()).toEqual([3, 4, 5]);
    expect(r.at(0)).toBe(3);
    expect(r.at(-1)).toBe(5);
    expect(r.last()).toBe(5);
    expect(Number.isNaN(r.at(3))).toBe(true);
    expect(r.extent()).toEqual({ min: 3, max: 5 });
  });

  it("rejects invalid capacity", () => {
    expect(() => new RingBuffer(0)).toThrow(RangeError);
  });

  it("SeriesRing keeps channels aligned and finds nearest samples", () => {
    const s = new SeriesRing(4, ["a", "b"] as const);
    s.push(10, { a: 1 });
    s.push(20, { a: 2, b: 5 });
    s.push(30, { a: null, b: 6 });
    expect(Number.isNaN(s.channel("b").at(0))).toBe(true);
    expect(Number.isNaN(s.channel("a").at(2))).toBe(true);
    expect(s.nearestIndex(0)).toBe(0);
    expect(s.nearestIndex(24)).toBe(1);
    expect(s.nearestIndex(26)).toBe(2);
    expect(s.nearestIndex(100)).toBe(2);
  });
});

describe("dB / time scales", () => {
  const ds = { minDb: -90, maxDb: 0, top: 10, bottom: 100 };
  it("maps dB to y and back", () => {
    expect(dbToY(0, ds)).toBe(10);
    expect(dbToY(-90, ds)).toBe(100);
    expect(dbToY(-45, ds)).toBe(55);
    expect(dbToY(20, ds)).toBe(10); // clamped
    expect(yToDb(55, ds)).toBeCloseTo(-45);
    expect(yToDb(500, ds)).toBe(-90);
    for (const db of [-80, -33.3, -1]) expect(yToDb(dbToY(db, ds), ds)).toBeCloseTo(db);
  });
  it("builds grid lines", () => {
    expect(dbGridLines(ds, 30)).toEqual([0, -30, -60, -90]);
    expect(dbGridLines(ds, 0)).toEqual([]);
  });
  it("maps time to x", () => {
    const ts = { now: 10_000, windowMs: 10_000, left: 0, right: 100 };
    expect(timeToX(10_000, ts)).toBe(100);
    expect(timeToX(0, ts)).toBe(0);
    expect(timeToX(5_000, ts)).toBe(50);
    expect(xToTime(25, ts)).toBe(2_500);
  });
});

describe("coordinate mapping", () => {
  it("letterboxes content", () => {
    const r = fitContain({ x: 0, y: 0, width: 200, height: 200 }, 100, 200);
    expect(r).toEqual({ x: 50, y: 0, width: 100, height: 200 });
    expect(toNormalized(10, 100, r)).toBeNull(); // in the left bar
    expect(toNormalized(100, 100, r)).toEqual({ u: 0.5, v: 0.5 });
  });

  it("resolves point sizes with rotation and fallback", () => {
    expect(resolveScreenPoints(1179, 2556, { width: 393, height: 852 })).toEqual({ width: 393, height: 852 });
    expect(resolveScreenPoints(2556, 1179, { width: 393, height: 852 })).toEqual({ width: 852, height: 393 });
    expect(resolveScreenPoints(1179, 2556, null)).toEqual({ width: 393, height: 852 });
  });

  it("classifies tap / long-press / swipe", () => {
    const content = { x: 0, y: 0, width: 393, height: 852 };
    const screen = { width: 393, height: 852 };
    expect(classifyGesture({ x: 100, y: 200, t: 0 }, { x: 102, y: 201, t: 120 }, content, screen)).toEqual({ kind: "tap", x: 100, y: 200 });
    expect(classifyGesture({ x: 100, y: 200, t: 0 }, { x: 100, y: 200, t: 800 }, content, screen)).toEqual({ kind: "longPress", x: 100, y: 200, durationMs: 800 });
    expect(classifyGesture({ x: 100, y: 700, t: 0 }, { x: 100, y: 100, t: 250 }, content, screen)).toEqual({
      kind: "swipe", fromX: 100, fromY: 700, toX: 100, toY: 100, durationMs: 250,
    });
    // Swipe ending outside is clamped to the edge.
    const g = classifyGesture({ x: 100, y: 100, t: 0 }, { x: 500, y: 100, t: 20 }, content, screen);
    expect(g).toEqual({ kind: "swipe", fromX: 100, fromY: 100, toX: 393, toY: 100, durationMs: 50 });
    // Press starting in the letterbox is ignored.
    expect(classifyGesture({ x: -5, y: 10, t: 0 }, { x: -5, y: 10, t: 10 }, content, screen)).toBeNull();
  });

  it("scales canvas pixels to device points", () => {
    const content = { x: 0, y: 0, width: 196.5, height: 426 }; // half size
    const g = classifyGesture({ x: 98.25, y: 213, t: 0 }, { x: 98.25, y: 213, t: 10 }, content, { width: 393, height: 852 });
    expect(g).toEqual({ kind: "tap", x: 196.5, y: 426 });
  });
});

describe("log filtering", () => {
  it("compiles search and reports invalid regex", () => {
    expect(compileSearch("").regex).toBeNull();
    const ok = compileSearch("peak");
    expect(ok.regex?.flags).toContain("i");
    const bad = compileSearch("(unclosed");
    expect(bad.regex).toBeNull();
    expect(bad.error).toBeTruthy();
  });

  it("matches levels and search (stateless with global regex)", () => {
    const search = compileSearch("peak").regex;
    const filter = { levels: new Set(["notice"] as const), search };
    expect(entryMatches(entry(), filter)).toBe(true);
    expect(entryMatches(entry(), filter)).toBe(true); // lastIndex must not leak
    expect(entryMatches(entry({ level: "error" }), filter)).toBe(false);
    expect(entryMatches(entry({ message: "hello" }), filter)).toBe(false);
    expect(entryMatches(entry({ message: "x", process: "PeakApp" }), filter)).toBe(true);
  });

  it("assigns row tones", () => {
    expect(rowTone(entry({ level: "fault" }))).toBe("fault");
    expect(rowTone(entry({ level: "warning" }))).toBe("warning");
    expect(rowTone(entry({ message: "TRANSIENT ONSET DETECTED" }))).toBe("transient");
    expect(rowTone(entry())).toBe("audio");
    expect(rowTone(entry({ message: "hello", level: "debug" }))).toBe("debug");
    expect(rowTone(entry({ message: "hello" }))).toBe("default");
  });

  it("highlights search matches over keywords and covers the whole text", () => {
    const text = "Peak (dB): -12.4 TRANSIENT ONSET DETECTED";
    const segs = highlightSegments(text, compileSearch("12").regex);
    expect(segs.map((s) => s.text).join("")).toBe(text);
    expect(segs.find((s) => s.kind === "transient")?.text).toBe("TRANSIENT ONSET DETECTED");
    expect(segs.find((s) => s.kind === "audio")?.text).toBe("Peak (dB)");
    // "-12.4 dB" would be audio but "12" overlaps it as a match.
    expect(segs.some((s) => s.kind === "match" && s.text === "12")).toBe(true);
  });

  it("survives zero-length regexes", () => {
    const segs = highlightSegments("abc", compileSearch("x*").regex);
    expect(segs.map((s) => s.text).join("")).toBe("abc");
  });

  it("formats export lines like idevicesyslog", () => {
    expect(formatLogLine(entry({ subsystem: "com.x" }))).toBe(
      "2026-11-28T10:00:00.000Z iPhone Runner(com.x)[412] <Notice>: Peak (dB): -12.4",
    );
  });
});

describe("LogStore", () => {
  it("maintains a filtered view and evicts in chunks", () => {
    const store = new LogStore(10);
    const batch = Array.from({ length: 12 }, (_, i) => entry({ seq: i, level: i % 2 ? "error" : "info", message: `m${i}` }));
    store.append(batch);
    // 12 ≤ 10 * 1.1 = 11? no → trimmed to exactly 10.
    expect(store.size).toBe(10);
    expect(store.visibleAt(0)?.seq).toBe(2);
    store.setFilter({ levels: new Set(["error"] as const), search: null });
    expect(store.visibleCount).toBe(5);
    expect(store.visibleEntries().every((e) => e.level === "error")).toBe(true);
    store.append([entry({ seq: 100, level: "error" }), entry({ seq: 101, level: "info" })]);
    // 12 > 11 again: the two oldest (one error) are evicted, one error added.
    expect(store.visibleCount).toBe(5);
    expect(store.visibleAt(store.visibleCount - 1)?.seq).toBe(100);
    expect(store.isFiltered()).toBe(true);
    store.clear();
    expect(store.size).toBe(0);
    expect(store.visibleCount).toBe(0);
  });

  it("handles 50k entries quickly", () => {
    const store = new LogStore(50_000);
    const big = Array.from({ length: 60_000 }, (_, i) => entry({ seq: i }));
    const t0 = performance.now();
    store.append(big);
    store.setFilter({ levels: new Set(["notice"] as const), search: compileSearch("peak").regex });
    expect(performance.now() - t0).toBeLessThan(2000);
    expect(store.size).toBeLessThanOrEqual(55_000);
    expect(store.visibleCount).toBe(store.size);
  });
});

describe("reducer", () => {
  const progress = (stage: BuildProgress["stage"], buildId = "b1", percent: number | null = null): AppEvent => ({
    type: "buildProgress",
    payload: { buildId, stage, percent, message: stage, timestamp: "2026-11-28T10:00:00Z" },
  });

  it("tracks build stages and stepper status", () => {
    let s = reduceAll(initialState(), [progress("queued"), progress("syncingSources"), progress("compiling", "b1", 40)], 1000);
    expect(s.build.stage).toBe("compiling");
    expect(s.build.startedAt).toBe(1000);
    expect(stepStatus(s.build, "syncingSources")).toBe("done");
    expect(stepStatus(s.build, "compiling")).toBe("active");
    expect(stepStatus(s.build, "signing")).toBe("pending");
    s = reduce(s, progress("failed"), 5000);
    expect(s.build.finishedAt).toBe(5000);
    expect(stepStatus(s.build, "compiling")).toBe("failed");
    expect(stepStatus(s.build, "syncingSources")).toBe("done");
    // A new build id resets the view.
    s = reduce(s, progress("queued", "b2"), 6000);
    expect(s.build.buildId).toBe("b2");
    expect(s.build.furthest).toBe("queued");
    expect(s.build.failedAt).toBeNull();
  });

  it("continues a run when deploy stages follow a pipeline completion", () => {
    let s = reduceAll(initialState(), [progress("exporting"), progress("completed")]);
    expect(stepStatus(s.build, "exporting")).toBe("done");
    expect(stepStatus(s.build, "signing")).toBe("pending");
    s = reduceAll(s, [progress("signing"), progress("deploying"), progress("completed")]);
    expect(stepStatus(s.build, "deploying")).toBe("done");
  });

  it("aggregates audio metrics", () => {
    const frame = (over: object): AppEvent => ({
      type: "audioTelemetry",
      payload: { seq: 1, timestamp: "t", peakDb: null, rmsDb: null, noiseFloorDb: null, thresholdDb: null, transient: null, counter: null, source: "Runner", ...over },
    });
    const s = reduceAll(initialState(), [
      frame({ peakDb: -20 }),
      frame({ peakDb: -10, transient: { label: "CLICK", magnitudeDb: -10 } }),
      frame({ peakDb: -30, counter: { name: "onsets", value: 1 }, noiseFloorDb: -60 }),
    ]);
    expect(s.audio.peakDb).toBe(-30);
    expect(s.audio.maxPeakDb).toBe(-10);
    expect(s.audio.transientCount).toBe(1);
    expect(s.audio.counters).toEqual({ onsets: 1 });
    expect(s.audio.noiseFloorDb).toBe(-60);
    expect(s.audio.frames).toBe(3);
  });

  it("keeps device info across reconnects and bounds CPU history", () => {
    const info = { udid: "u1", name: "Phone", productType: "iPhone16,1", productVersion: "18.1", buildVersion: "22B83", deviceClass: "iPhone", serialNumber: null };
    let s = reduce(initialState(), { type: "deviceStatus", payload: { udid: "u1", state: "ready", info, message: null } });
    s = reduce(s, { type: "deviceStatus", payload: { udid: "u1", state: "disconnected", info: null, message: null } });
    expect(s.deviceInfo?.name).toBe("Phone");
    s = reduce(s, { type: "deviceStatus", payload: { udid: "u2", state: "usbDetected", info: null, message: null } });
    expect(s.deviceInfo).toBeNull();
    for (let i = 0; i < 100; i++) {
      s = reduce(s, { type: "vmTelemetry", payload: { timestamp: "t", cpuPercent: i, memUsedBytes: 1, memLimitBytes: 2, netRxBytes: 0, netTxBytes: 0, pids: 1 } });
    }
    expect(s.cpuHistory.length).toBe(60);
    expect(s.cpuHistory.at(-1)).toBe(99);
  });

  it("returns the same state for notifications", () => {
    const s = initialState();
    expect(reduce(s, { type: "notification", payload: { level: "info", title: "x", message: "y" } })).toBe(s);
  });

  it("computes overall progress", () => {
    expect(overallPercent(null, null)).toBe(0);
    expect(overallPercent("completed", null)).toBe(100);
    expect(overallPercent("syncingSources", 0)).toBe(0);
    expect(overallPercent("deploying", 100)).toBe(100);
  });
});

describe("H.264 helpers", () => {
  // SPS (High@4.0) + PPS + IDR with mixed 4/3-byte start codes.
  const au = new Uint8Array([0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0xac, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80, 0, 0, 1, 0x65, 0x88, 0x84]);
  it("splits Annex-B NAL units", () => {
    expect(splitAnnexB(au).map((n) => n.type)).toEqual([7, 8, 5]);
    expect(containsIdr(au)).toBe(true);
  });
  it("derives the codec string", () => {
    expect(codecFromAccessUnit(au)).toBe("avc1.640028");
    expect(codecFromAccessUnit(new Uint8Array([0, 0, 1, 0x41, 1]))).toBeNull();
  });
  it("round-trips base64", () => {
    const bytes = new Uint8Array(70_000).map((_, i) => i % 251);
    expect(base64ToBytes(bytesToBase64(bytes))).toEqual(bytes);
  });
});

describe("misc", () => {
  it("RateMeter measures events/s", () => {
    const m = new RateMeter(1000, 10);
    for (let t = 0; t < 1000; t += 10) m.add(1, t);
    expect(m.rate(999)).toBeCloseTo(100, -1);
    expect(m.rate(5000)).toBe(0);
  });
  it("formats bytes and durations", () => {
    expect(formatBytes(1536)).toBe("1.5 KiB");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatDuration(83_450)).toBe("1:23");
    expect(formatDuration(4_000_000)).toBe("1:06:40");
  });
});

describe("mock data", async () => {
  const { synthAudio, mulberry32, mockDoctorChecks } = await import("../mock");
  it("synthesizes audio inside the graph range", () => {
    const r = mulberry32(1);
    for (let t = 0; t < 30; t += 0.05) {
      const s = synthAudio(t, r);
      for (const v of [s.rmsDb, s.peakDb, s.noiseFloorDb]) {
        expect(v).toBeGreaterThanOrEqual(-90);
        expect(v).toBeLessThanOrEqual(0);
      }
      expect(s.peakDb).toBeGreaterThanOrEqual(s.rmsDb);
    }
  });
  it("produces unique doctor check ids", () => {
    const ids = mockDoctorChecks().map((c) => c.id);
    expect(new Set(ids).size).toBe(ids.length);
  });
});
