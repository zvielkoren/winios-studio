/**
 * Minimal Annex-B H.264 helpers for feeding WebCodecs `VideoDecoder`:
 * NAL unit splitting, SPS → RFC 6381 codec string, and base64 decoding of the
 * frame payloads delivered over the Tauri `Channel`.
 */

/** NAL unit types we care about. */
export const NAL_IDR = 5;
export const NAL_SPS = 7;
export const NAL_PPS = 8;

/** A NAL unit view (without its start code). */
export interface NalUnit {
  type: number;
  data: Uint8Array;
}

/** Split an Annex-B byte stream on `00 00 01` / `00 00 00 01` start codes. */
export function splitAnnexB(bytes: Uint8Array): NalUnit[] {
  const starts: { at: number; len: number }[] = [];
  for (let i = 0; i + 2 < bytes.length; i++) {
    if (bytes[i] === 0 && bytes[i + 1] === 0) {
      if (bytes[i + 2] === 1) {
        starts.push({ at: i, len: 3 });
        i += 2;
      } else if (bytes[i + 2] === 0 && i + 3 < bytes.length && bytes[i + 3] === 1) {
        starts.push({ at: i, len: 4 });
        i += 3;
      }
    }
  }
  const units: NalUnit[] = [];
  for (let k = 0; k < starts.length; k++) {
    const s = starts[k];
    if (!s) continue;
    const begin = s.at + s.len;
    const end = k + 1 < starts.length ? (starts[k + 1]?.at ?? bytes.length) : bytes.length;
    if (end <= begin) continue;
    const data = bytes.subarray(begin, end);
    units.push({ type: (data[0] ?? 0) & 0x1f, data });
  }
  return units;
}

const hex2 = (n: number) => n.toString(16).padStart(2, "0").toUpperCase();

/**
 * RFC 6381 codec string (`avc1.PPCCLL`) from an SPS NAL unit, e.g.
 * `avc1.640028` for High profile level 4.0.
 */
export function codecFromSps(sps: Uint8Array): string | null {
  if (sps.length < 4 || ((sps[0] ?? 0) & 0x1f) !== NAL_SPS) return null;
  return `avc1.${hex2(sps[1] ?? 0)}${hex2(sps[2] ?? 0)}${hex2(sps[3] ?? 0)}`;
}

/** Find the codec string in an access unit, if it carries an SPS. */
export function codecFromAccessUnit(bytes: Uint8Array): string | null {
  for (const nal of splitAnnexB(bytes)) {
    if (nal.type === NAL_SPS) return codecFromSps(nal.data);
  }
  return null;
}

/** Whether the access unit contains an IDR slice. */
export function containsIdr(bytes: Uint8Array): boolean {
  return splitAnnexB(bytes).some((n) => n.type === NAL_IDR);
}

/** Decode a base64 string to bytes (uses `atob`, available in WebView2 and Node ≥ 16). */
export function base64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** Encode bytes as base64 (used by the mock backend). */
export function bytesToBase64(bytes: Uint8Array): string {
  let bin = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(bin);
}
