import type { MacAddress } from "./types.js";

export const PROTOCOL_VERSION = 2;

export const FRAME_CLIENT_BATCH = 0x01;
export const FRAME_SERVER_PACKET = 0x02;

export const MAX_BATCH_COUNT = 64;
export const MAX_PAYLOAD_BYTES = 65000;
export const MAX_FRAME_BYTES = 65536;

export const BROADCAST_MAC: readonly [
  number,
  number,
  number,
  number,
  number,
  number,
] = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

export type RegionCode =
  | "wnam"
  | "enam"
  | "sam"
  | "weur"
  | "eeur"
  | "me"
  | "afr"
  | "apac"
  | "apac-ne"
  | "apac-se"
  | "oc";

export const REGION_LABELS: Readonly<Record<RegionCode, string>> = {
  wnam: "NA-West",
  enam: "NA-East",
  sam: "South America",
  weur: "EU-West",
  eeur: "EU-East",
  me: "Middle East",
  afr: "Africa",
  apac: "APAC",
  "apac-ne": "Asia-NE",
  "apac-se": "Asia-SE",
  oc: "Oceania",
};

export interface CfGeoHint {
  continent?: string;
  country?: string;
  latitude?: string | number;
  longitude?: string | number;
}

export interface ResolvedRegion {
  region: RegionCode;
  regionLabel: string;
}

export function isRegionCode(value: string): value is RegionCode {
  return (
    value === "wnam" ||
    value === "enam" ||
    value === "sam" ||
    value === "weur" ||
    value === "eeur" ||
    value === "me" ||
    value === "afr" ||
    value === "apac" ||
    value === "apac-ne" ||
    value === "apac-se" ||
    value === "oc"
  );
}

const MIDDLE_EAST_COUNTRIES = new Set([
  "AE",
  "BH",
  "CY",
  "IL",
  "IQ",
  "IR",
  "JO",
  "KW",
  "LB",
  "OM",
  "PS",
  "QA",
  "SA",
  "SY",
  "TR",
  "YE",
]);

const NE_ASIA_COUNTRIES = new Set(["JP", "KR", "KP", "TW", "HK", "MO", "MN"]);

const SE_ASIA_COUNTRIES = new Set([
  "BN",
  "ID",
  "KH",
  "LA",
  "MM",
  "MY",
  "PH",
  "SG",
  "TH",
  "TL",
  "VN",
]);

function parseCoord(raw: string | number | undefined): number | undefined {
  if (raw === undefined || raw === null || raw === "") {
    return undefined;
  }
  const n = Number(raw);
  return Number.isFinite(n) ? n : undefined;
}

export function resolveRegion(
  requested: unknown,
  cf?: CfGeoHint,
): ResolvedRegion {
  if (typeof requested === "string") {
    const normalized = requested.trim().toLowerCase();
    if (isRegionCode(normalized)) {
      return {
        region: normalized,
        regionLabel: REGION_LABELS[normalized],
      };
    }
  }

  const continent =
    typeof cf?.continent === "string" ? cf.continent.trim().toUpperCase() : "";
  const country =
    typeof cf?.country === "string" ? cf.country.trim().toUpperCase() : "";
  const lat = parseCoord(cf?.latitude);
  const lon = parseCoord(cf?.longitude);

  let region: RegionCode = "enam";
  if (continent === "SA") {
    region = "sam";
  } else if (continent === "AF") {
    region = "afr";
  } else if (continent === "OC") {
    region = "oc";
  } else if (continent === "EU") {
    region = lon !== undefined && lon >= 18 ? "eeur" : "weur";
  } else if (continent === "AS") {
    if (MIDDLE_EAST_COUNTRIES.has(country) || (lon !== undefined && lon < 62)) {
      region = "me";
    } else if (
      NE_ASIA_COUNTRIES.has(country) ||
      (lon !== undefined && lat !== undefined && lon >= 115 && lat >= 22)
    ) {
      region = "apac-ne";
    } else if (
      SE_ASIA_COUNTRIES.has(country) ||
      (lon !== undefined && lat !== undefined && lon >= 92 && lat < 22)
    ) {
      region = "apac-se";
    } else {
      region = "apac";
    }
  } else if (continent === "NA") {
    region = lon !== undefined && lon < -100 ? "wnam" : "enam";
  }

  return {
    region,
    regionLabel: REGION_LABELS[region],
  };
}

function stripControlChars(input: string): string {
  // Replace whitespace controls (\t, \n, \r) with space, strip ASCII/C1 control and Unicode format/BiDi chars.
  return input
    .replace(/[\r\n\t]+/g, " ")
    .replace(/[\p{Cc}\p{Cf}]/gu, "");
}

function sliceCodePoints(input: string, maxChars: number): string {
  const chars = Array.from(input);
  if (chars.length <= maxChars) {
    return input;
  }
  return chars.slice(0, maxChars).join("");
}

export function sanitizeRoomName(raw: unknown): string {
  if (typeof raw !== "string") {
    return "Kid Icarus Room";
  }
  const cleaned = sliceCodePoints(stripControlChars(raw).trim(), 40).trim();
  return cleaned.length > 0 ? cleaned : "Kid Icarus Room";
}

export function sanitizeDescription(raw: unknown): string {
  if (typeof raw !== "string") {
    return "";
  }
  return sliceCodePoints(stripControlChars(raw).trim(), 120).trim();
}

const RESERVED_NICKNAMES = new Set(["room", "system", "server", "host"]);

export function sanitizeNickname(raw: unknown): string {
  if (typeof raw !== "string") {
    return "Player";
  }
  const cleaned = sliceCodePoints(
    stripControlChars(raw).trim().replace(/^\*+\s*/, ""),
    16,
  ).trim();
  if (cleaned.length === 0 || RESERVED_NICKNAMES.has(cleaned.toLowerCase())) {
    return "Player";
  }
  return cleaned;
}

export function sanitizeGame(raw: unknown): string {
  if (typeof raw !== "string") {
    return "";
  }
  return sliceCodePoints(stripControlChars(raw).trim(), 128).trim();
}

export function sanitizeChat(raw: unknown): string | null {
  if (typeof raw !== "string") {
    return null;
  }
  const cleaned = sliceCodePoints(stripControlChars(raw).trim(), 200).trim();
  return cleaned.length > 0 ? cleaned : null;
}

export function sanitizePassword(raw: unknown): string {
  if (typeof raw !== "string") {
    return "";
  }
  return sliceCodePoints(raw, 64);
}

export function sanitizeMaxPlayers(raw: unknown, upperLimit = 6): number {
  const effectiveMax = Math.min(
    6,
    Math.max(2, Number.isFinite(upperLimit) ? Math.trunc(upperLimit) : 6),
  );
  if (raw === undefined || raw === null || raw === "") {
    return effectiveMax;
  }
  const parsed = typeof raw === "number" ? raw : Number(raw);
  if (!Number.isFinite(parsed)) {
    return effectiveMax;
  }
  const intVal = Math.trunc(parsed);
  if (intVal < 2) {
    return 2;
  }
  if (intVal > effectiveMax) {
    return effectiveMax;
  }
  return intVal;
}

export function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i].toString(16).padStart(2, "0");
  }
  return out;
}

export function generateSalt(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return bytesToHex(bytes);
}

export async function sha256Hex(input: string): Promise<string> {
  const data = new TextEncoder().encode(input);
  const digest = await crypto.subtle.digest("SHA-256", data);
  return bytesToHex(new Uint8Array(digest));
}

export async function hashPassword(
  password: string,
  salt?: string,
): Promise<{ salt: string; hash: string }> {
  const actualSalt = salt ?? generateSalt();
  const hash = await sha256Hex(`${actualSalt}:${password}`);
  return { salt: actualSalt, hash };
}

export function constantTimeEqual(a: string, b: string): boolean {
  const enc = new TextEncoder();
  const bufA = enc.encode(a);
  const bufB = enc.encode(b);
  const maxLen = Math.max(bufA.length, bufB.length);
  let diff = bufA.length ^ bufB.length;
  for (let i = 0; i < maxLen; i++) {
    diff |= (bufA[i] ?? 0) ^ (bufB[i] ?? 0);
  }
  return diff === 0;
}

export async function verifyPassword(
  password: string,
  salt: string,
  expectedHash: string,
): Promise<boolean> {
  if (!salt || !expectedHash) {
    return false;
  }
  const { hash } = await hashPassword(password, salt);
  return constantTimeEqual(hash, expectedHash);
}

export const ROOM_ID_REGEX = /^rm_[0-9a-f]{16,32}$/;

export function isValidRoomId(id: string): boolean {
  return ROOM_ID_REGEX.test(id);
}

export function generateRoomId(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return `rm_${bytesToHex(bytes)}`;
}

export function makeVirtualMac(slot: number): MacAddress {
  if (!Number.isInteger(slot) || slot < 1 || slot > 6) {
    throw new RangeError(`Invalid MAC slot: ${slot}`);
  }
  return [0x02, 0x5a, 0x4b, 0x00, 0x00, slot];
}

export function macEquals(
  a: readonly number[] | Uint8Array,
  b: readonly number[] | Uint8Array,
): boolean {
  if (a.length !== 6 || b.length !== 6) {
    return false;
  }
  return (
    a[0] === b[0] &&
    a[1] === b[1] &&
    a[2] === b[2] &&
    a[3] === b[3] &&
    a[4] === b[4] &&
    a[5] === b[5]
  );
}

export function isBroadcastMac(mac: readonly number[] | Uint8Array): boolean {
  return macEquals(mac, BROADCAST_MAC);
}

export function parseMacAddress(raw: unknown): MacAddress | null {
  if (!Array.isArray(raw) || raw.length !== 6) {
    return null;
  }
  const out: number[] = new Array(6);
  for (let i = 0; i < 6; i++) {
    const byte = raw[i];
    if (
      typeof byte !== "number" ||
      !Number.isInteger(byte) ||
      byte < 0 ||
      byte > 255
    ) {
      return null;
    }
    out[i] = byte;
  }
  return out as MacAddress;
}

export interface ClientBatchEntry {
  destMac: Uint8Array;
  payload: Uint8Array;
}

/**
 * Parses Client -> Room binary frame (`0x01`):
 * `[0x01][count: u8 (1..=64)]` followed by `count` entries of
 * `[dest_mac: 6 bytes][len: u16 LE][payload: len bytes]`.
 * Returns `null` on any malformed framing, bounds violation, or trailing bytes.
 */
export function decodeClientBatch(frame: Uint8Array): ClientBatchEntry[] | null {
  if (frame.byteLength < 2 || frame.byteLength > MAX_FRAME_BYTES) {
    return null;
  }
  if (frame[0] !== FRAME_CLIENT_BATCH) {
    return null;
  }
  const count = frame[1];
  if (count < 1 || count > MAX_BATCH_COUNT) {
    return null;
  }

  const entries: ClientBatchEntry[] = new Array(count);
  let offset = 2;

  for (let i = 0; i < count; i++) {
    if (offset + 8 > frame.byteLength) {
      return null;
    }
    const destMac = frame.subarray(offset, offset + 6);
    const payloadLen = frame[offset + 6] | (frame[offset + 7] << 8);
    if (payloadLen > MAX_PAYLOAD_BYTES) {
      return null;
    }
    const payloadStart = offset + 8;
    const payloadEnd = payloadStart + payloadLen;
    if (payloadEnd > frame.byteLength) {
      return null;
    }
    entries[i] = {
      destMac,
      payload: frame.subarray(payloadStart, payloadEnd),
    };
    offset = payloadEnd;
  }

  if (offset !== frame.byteLength) {
    return null;
  }

  return entries;
}

/**
 * Encodes a Client -> Room (`0x01`) batch binary frame.
 */
export function encodeClientBatch(
  entries: ReadonlyArray<{
    destMac: readonly number[] | Uint8Array;
    payload: Uint8Array;
  }>,
): Uint8Array {
  if (entries.length < 1 || entries.length > MAX_BATCH_COUNT) {
    throw new RangeError(`Batch count out of range: ${entries.length}`);
  }
  let totalLen = 2;
  for (const entry of entries) {
    if (entry.destMac.length !== 6) {
      throw new RangeError("Destination MAC must be 6 bytes");
    }
    if (entry.payload.byteLength > MAX_PAYLOAD_BYTES) {
      throw new RangeError(
        `Payload exceeds max length: ${entry.payload.byteLength}`,
      );
    }
    totalLen += 8 + entry.payload.byteLength;
  }
  if (totalLen > MAX_FRAME_BYTES) {
    throw new RangeError(`Batch frame exceeds max length: ${totalLen}`);
  }

  const out = new Uint8Array(totalLen);
  out[0] = FRAME_CLIENT_BATCH;
  out[1] = entries.length;
  let offset = 2;

  for (const entry of entries) {
    out[offset] = entry.destMac[0];
    out[offset + 1] = entry.destMac[1];
    out[offset + 2] = entry.destMac[2];
    out[offset + 3] = entry.destMac[3];
    out[offset + 4] = entry.destMac[4];
    out[offset + 5] = entry.destMac[5];
    const len = entry.payload.byteLength;
    out[offset + 6] = len & 0xff;
    out[offset + 7] = (len >> 8) & 0xff;
    out.set(entry.payload, offset + 8);
    offset += 8 + len;
  }

  return out;
}

/**
 * Encodes Room -> Client (`0x02`) binary frame:
 * `[0x02][src_mac: 6 bytes][len: u16 LE][payload: len bytes]`.
 */
export function encodeServerPacket(
  srcMac: readonly number[] | Uint8Array,
  payload: Uint8Array,
): Uint8Array {
  if (srcMac.length !== 6) {
    throw new RangeError("Source MAC must be 6 bytes");
  }
  const len = payload.byteLength;
  if (len > MAX_PAYLOAD_BYTES) {
    throw new RangeError(`Payload exceeds max length: ${len}`);
  }
  const out = new Uint8Array(1 + 6 + 2 + len);
  out[0] = FRAME_SERVER_PACKET;
  out[1] = srcMac[0];
  out[2] = srcMac[1];
  out[3] = srcMac[2];
  out[4] = srcMac[3];
  out[5] = srcMac[4];
  out[6] = srcMac[5];
  out[7] = len & 0xff;
  out[8] = (len >> 8) & 0xff;
  out.set(payload, 9);
  return out;
}

/**
 * Decodes Room -> Client (`0x02`) binary frame.
 */
export function decodeServerPacket(
  frame: Uint8Array,
): { srcMac: Uint8Array; payload: Uint8Array } | null {
  if (frame.byteLength < 9 || frame.byteLength > MAX_FRAME_BYTES) {
    return null;
  }
  if (frame[0] !== FRAME_SERVER_PACKET) {
    return null;
  }
  const srcMac = frame.subarray(1, 7);
  const len = frame[7] | (frame[8] << 8);
  if (len > MAX_PAYLOAD_BYTES) {
    return null;
  }
  if (9 + len !== frame.byteLength) {
    return null;
  }
  return {
    srcMac,
    payload: frame.subarray(9, 9 + len),
  };
}
