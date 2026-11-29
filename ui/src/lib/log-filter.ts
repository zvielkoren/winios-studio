/**
 * Pure syslog filtering, severity classification and search/keyword
 * highlighting for the SYS-LOG terminal.
 */

import type { LogLevel, SyslogEntry } from "../types";

/** Result of compiling the user's search box text. */
export interface CompiledSearch {
  /** `null` when the search box is empty or the pattern is invalid. */
  regex: RegExp | null;
  /** Human-readable parser error for the invalid-regex indicator. */
  error: string | null;
  /** The raw source text. */
  source: string;
}

/**
 * Compile the search box contents as a case-insensitive regular expression.
 * Never throws: an invalid pattern yields `{ regex: null, error }`.
 */
export function compileSearch(text: string, caseSensitive = false): CompiledSearch {
  const source = text;
  if (text.trim() === "") return { regex: null, error: null, source };
  try {
    return { regex: new RegExp(text, caseSensitive ? "g" : "gi"), error: null, source };
  } catch (e) {
    const message = e instanceof Error ? e.message : String(e);
    // Strip the redundant "Invalid regular expression: /.../gi: " prefix.
    const short = message.replace(/^Invalid regular expression: \/.*\/[a-z]*: /, "");
    return { regex: null, error: short, source };
  }
}

/** The text searched for a given entry (process, subsystem and message). */
export function searchableText(entry: SyslogEntry): string {
  return entry.subsystem
    ? `${entry.process} ${entry.subsystem} ${entry.message}`
    : `${entry.process} ${entry.message}`;
}

/** Test a global regex without leaking `lastIndex` state between calls. */
export function regexTest(regex: RegExp, text: string): boolean {
  regex.lastIndex = 0;
  const ok = regex.test(text);
  regex.lastIndex = 0;
  return ok;
}

/** UI-side filter state. */
export interface ViewFilter {
  levels: ReadonlySet<LogLevel>;
  search: RegExp | null;
}

/** Whether an entry is visible under the current filter. */
export function entryMatches(entry: SyslogEntry, filter: ViewFilter): boolean {
  if (!filter.levels.has(entry.level)) return false;
  if (filter.search && !regexTest(filter.search, searchableText(entry))) return false;
  return true;
}

/** Row severity / keyword class used for coloring. */
export type RowTone = "fault" | "error" | "warning" | "transient" | "audio" | "debug" | "default";

const TRANSIENT_RE = /TRANSIENT/;
const AUDIO_RE = /\b(peak|rms|noise\s*floor|threshold|d[bB]FS|dB|audio|dsp|gain|onset)\b/i;

/** Pick the color tone of a row: severity first, then keywords. */
export function rowTone(entry: SyslogEntry): RowTone {
  switch (entry.level) {
    case "fault":
      return "fault";
    case "error":
      return "error";
    case "warning":
      return "warning";
    default:
      break;
  }
  if (TRANSIENT_RE.test(entry.message)) return "transient";
  if (AUDIO_RE.test(entry.message)) return "audio";
  if (entry.level === "debug") return "debug";
  return "default";
}

/** A run of message text with a highlight kind. */
export interface Segment {
  text: string;
  kind: "plain" | "match" | "audio" | "transient" | "error";
}

/** Keyword rules for message highlighting (applied when no search match overlaps). */
const KEYWORD_RULES: readonly { re: RegExp; kind: Segment["kind"] }[] = [
  { re: /TRANSIENT(?:\s+ONSET)?(?:\s+DETECTED)?/g, kind: "transient" },
  { re: /\b(?:Error|Fault|FAILED|failed|Exception|crash(?:ed)?)\b/g, kind: "error" },
  {
    re: /\b(?:Peak|RMS|Noise\s*Floor|Threshold)\b(?:\s*\(dB\))?|-?\d+(?:\.\d+)?\s*dB(?:FS)?\b/g,
    kind: "audio",
  },
];

interface Range {
  start: number;
  end: number;
  kind: Segment["kind"];
}

function collectRanges(text: string, re: RegExp, kind: Segment["kind"], limit: number): Range[] {
  const out: Range[] = [];
  const global = re.global ? re : new RegExp(re.source, `${re.flags}g`);
  global.lastIndex = 0;
  let m: RegExpExecArray | null;
  while ((m = global.exec(text)) !== null && out.length < limit) {
    if (m[0].length === 0) {
      // Zero-length match (e.g. `^` or `a*`): advance to avoid an infinite loop.
      global.lastIndex++;
      continue;
    }
    out.push({ start: m.index, end: m.index + m[0].length, kind });
  }
  global.lastIndex = 0;
  return out;
}

/**
 * Split `text` into segments: search matches take precedence over keyword
 * highlights; overlapping keyword ranges are dropped. Segments always cover
 * the whole string in order.
 */
export function highlightSegments(text: string, search: RegExp | null, limit = 64): Segment[] {
  const matches = search ? collectRanges(text, search, "match", limit) : [];
  const ranges: Range[] = [...matches];
  for (const rule of KEYWORD_RULES) {
    for (const r of collectRanges(text, rule.re, rule.kind, limit)) {
      if (!ranges.some((o) => r.start < o.end && o.start < r.end)) ranges.push(r);
    }
  }
  ranges.sort((a, b) => a.start - b.start);
  const out: Segment[] = [];
  let pos = 0;
  for (const r of ranges) {
    if (r.start < pos) continue;
    if (r.start > pos) out.push({ text: text.slice(pos, r.start), kind: "plain" });
    out.push({ text: text.slice(r.start, r.end), kind: r.kind });
    pos = r.end;
  }
  if (pos < text.length || out.length === 0) out.push({ text: text.slice(pos), kind: "plain" });
  return out;
}

/** Format an RFC 3339 timestamp as local `HH:MM:SS.mmm`. */
export function formatLogTime(ts: string): string {
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return ts.slice(11, 23);
  const p2 = (n: number) => String(n).padStart(2, "0");
  return `${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}.${String(d.getMilliseconds()).padStart(3, "0")}`;
}

/** One exported `.log` line (same shape as the backend's export). */
export function formatLogLine(e: SyslogEntry): string {
  const proc = e.subsystem ? `${e.process}(${e.subsystem})` : e.process;
  const pid = e.pid !== null ? `[${e.pid}]` : "";
  const level = e.level.charAt(0).toUpperCase() + e.level.slice(1);
  return `${e.timestamp} ${e.deviceName} ${proc}${pid} <${level}>: ${e.message}`;
}
