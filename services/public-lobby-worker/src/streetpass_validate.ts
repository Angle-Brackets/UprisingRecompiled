// Bit-for-bit TypeScript mirror of `crates/kiu-common/src/streetpass.rs`.
// Uses WebCrypto SHA-256 / HMAC-SHA256 (Workers runtime & Node 20+ compatible).

import { SKILL_PARAMS, STAR_PARAMS, WEAPON_NAMES } from "./streetpass_tables.js";

export const KIU_CEC_PROGRAM_ID = 0x00030000;
export const KIU_CEC_HMAC_KEY = new TextEncoder().encode(
  "12345678901234567890123456789012",
);
export const MSG_MAGIC = 0x6060;
export const MSG_HEADER_SIZE = 0x70;
export const HMAC_SIZE = 0x20;
export const KIU_GEM_BODY_SIZE = 296;
export const KIU_CEC_MIN_MSG_SIZE = MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE + HMAC_SIZE; // 440
export const KIU_CEC_MAX_MSG_SIZE = 4095;

export const CFL_WRAP_NONCE_OFFSET = 12;
export const CFL_WRAP_NONCE_SIZE = 10;

const CANON_TITLE_UTF16 = [
  0x57, 0x65, 0x61, 0x70, 0x6f, 0x6e, 0x20, 0x47, 0x65, 0x6d, 0x00,
]; // "Weapon Gem\0"
export const CANON_HDR_SIZE = MSG_HEADER_SIZE + (8 + 128); // 0xF8 (248 B)
export const CANON_CEC_MSG_SIZE = CANON_HDR_SIZE + KIU_GEM_BODY_SIZE + HMAC_SIZE; // 576 B

const MAX_EXTRA_HEADERS = 8;
const MAX_TYPE2_BYTES = 3_600; // Binary 40x40 RGB565 icon (real KIU emits 3200 B).
const MAX_TYPE4_BYTES = 128; // UTF-16LE title (real KIU emits 128 B).
const MAX_PROFILE_COUNT = 999_999_999;

export type GemRejectReason =
  | "BadMessageSize"
  | "BadMagicOrHeader"
  | "BadProgramId"
  | "BadSendMeta"
  | "BadExtraHeader"
  | "BadHmac"
  | "NonZeroPadding"
  | "BadSenderFlags"
  | "BadMiiContainer"
  | "BadSenderName"
  | "BadProfileStat"
  | "BadWeaponIdentity"
  | "BadWeaponStars"
  | "BadWeaponModifiers"
  | "BadWeaponExclusion"
  | "BadWeaponValue"
  | "BadOccupiedOrTail";

export interface ValidatedGem {
  canonicalCec: Uint8Array;
  canonicalB64: string;
  gemHash: string;
  weaponId: number;
  weaponName: string;
  weaponValue: number;
  senderName: string;
}

export type ValidationResult =
  | { ok: true; gem: ValidatedGem }
  | { ok: false; reason: GemRejectReason };

function readU16LE(buf: Uint8Array, off: number): number {
  return buf[off]! | (buf[off + 1]! << 8);
}

function readU32LE(buf: Uint8Array, off: number): number {
  return (
    (buf[off]! |
      (buf[off + 1]! << 8) |
      (buf[off + 2]! << 16) |
      (buf[off + 3]! << 24)) >>>
    0
  );
}

function writeU16LE(buf: Uint8Array, off: number, val: number): void {
  buf[off] = val & 0xff;
  buf[off + 1] = (val >>> 8) & 0xff;
}

function writeU32LE(buf: Uint8Array, off: number, val: number): void {
  buf[off] = val & 0xff;
  buf[off + 1] = (val >>> 8) & 0xff;
  buf[off + 2] = (val >>> 16) & 0xff;
  buf[off + 3] = (val >>> 24) & 0xff;
}

const f32Buf = new ArrayBuffer(4);
const f32View = new DataView(f32Buf);

function bitsToF32(bits: number): number {
  f32View.setUint32(0, bits >>> 0, true);
  return f32View.getFloat32(0, true);
}

function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i]!.toString(16).padStart(2, "0");
  }
  return out;
}

function constantTimeEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) {
    diff |= a[i]! ^ b[i]!;
  }
  return diff === 0;
}

let cachedHmacKey: CryptoKey | null = null;

export async function hmacSha256(
  keyBytes: Uint8Array,
  data: Uint8Array,
): Promise<Uint8Array> {
  let key: CryptoKey;
  if (keyBytes === KIU_CEC_HMAC_KEY && cachedHmacKey) {
    key = cachedHmacKey;
  } else {
    key = await crypto.subtle.importKey(
      "raw",
      keyBytes as BufferSource,
      { name: "HMAC", hash: "SHA-256" },
      false,
      ["sign"],
    );
    if (keyBytes === KIU_CEC_HMAC_KEY) {
      cachedHmacKey = key;
    }
  }
  const sig = await crypto.subtle.sign("HMAC", key, data as BufferSource);
  return new Uint8Array(sig);
}

export async function sha256Bytes(data: Uint8Array): Promise<Uint8Array> {
  const digest = await crypto.subtle.digest("SHA-256", data as BufferSource);
  return new Uint8Array(digest);
}

export async function aptWrapTag(
  nonceOffset: number,
  nonceSize: number,
  plaintext: Uint8Array,
): Promise<Uint8Array> {
  const prefix = new TextEncoder().encode("UNX_APT_WRAP_V1");
  const combined = new Uint8Array(prefix.length + 8 + plaintext.length);
  combined.set(prefix, 0);
  writeU32LE(combined, prefix.length, nonceOffset);
  writeU32LE(combined, prefix.length + 4, nonceSize);
  combined.set(plaintext, prefix.length + 8);
  const digest = await sha256Bytes(combined);
  return digest.subarray(0, 16);
}

export function crc16CcittBe(data: Uint8Array): number {
  let crc = 0;
  for (let i = 0; i < data.length; i++) {
    crc ^= data[i]! << 8;
    for (let b = 0; b < 8; b++) {
      if ((crc & 0x8000) !== 0) {
        crc = ((crc << 1) ^ 0x1021) & 0xffff;
      } else {
        crc = (crc << 1) & 0xffff;
      }
    }
  }
  return crc;
}

export function canonicalizeWeaponD0(d0: number): number {
  return ((d0 & 0x0027fc00) | 0x00180000) >>> 0;
}

export function isSafeUtf16Unit(ch: number): boolean {
  return !(
    ch < 0x0020 ||
    ch === 0x007f ||
    (ch >= 0x0080 && ch <= 0x009f) ||
    ch === 0x061c ||
    (ch >= 0x200e && ch <= 0x200f) ||
    (ch >= 0x202a && ch <= 0x202e) ||
    (ch >= 0x2066 && ch <= 0x2069) ||
    (ch >= 0xd800 && ch <= 0xdfff) ||
    ch >= 0xfffe
  );
}

export function isWeaponGroupExcluded(
  weaponId: number,
  limitGroup: number,
): boolean {
  switch (limitGroup) {
    case 5:
      return weaponId === 71;
    case 6:
      return (
        weaponId === 12 ||
        weaponId === 14 ||
        weaponId === 16 ||
        weaponId === 18 ||
        weaponId === 26 ||
        weaponId === 27 ||
        weaponId === 32 ||
        weaponId === 71 ||
        weaponId === 96 ||
        weaponId === 98 ||
        weaponId === 99 ||
        weaponId === 101 ||
        weaponId === 104
      );
    case 7:
      return weaponId === 31 || weaponId === 90 || weaponId === 91;
    case 8:
    case 9:
      return weaponId >= 60 && weaponId <= 71;
    default:
      return false;
  }
}

export function base64Encode(bytes: Uint8Array): string {
  let bin = "";
  for (let i = 0; i < bytes.length; i++) {
    bin += String.fromCharCode(bytes[i]!);
  }
  return btoa(bin);
}

const STRICT_B64_REGEX = /^[A-Za-z0-9+/]*={0,2}$/;

export function base64DecodeStrict(input: string): Uint8Array | null {
  if (input.length === 0) return new Uint8Array(0);
  if ((input.length & 3) !== 0 || !STRICT_B64_REGEX.test(input)) return null;
  const eqIdx = input.indexOf("=");
  if (eqIdx !== -1) {
    const tail = input.slice(eqIdx);
    if (tail !== "=" && tail !== "==") return null;
  }
  let bin: string;
  try {
    bin = atob(input);
  } catch {
    return null;
  }
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) {
    out[i] = bin.charCodeAt(i);
  }
  // Reject non-canonical trailing padding bits.
  if (base64Encode(out) !== input) return null;
  return out;
}

export async function validateAndCanonicalizeGem(
  raw: Uint8Array,
): Promise<ValidationResult> {
  const fail = (reason: GemRejectReason): ValidationResult => ({
    ok: false,
    reason,
  });

  if (raw.length < KIU_CEC_MIN_MSG_SIZE || raw.length > KIU_CEC_MAX_MSG_SIZE) {
    return fail("BadMessageSize");
  }

  const magic = readU16LE(raw, 0x00);
  const pad = readU16LE(raw, 0x02);
  const msgSize = readU32LE(raw, 0x04);
  const hdrSize = readU32LE(raw, 0x08);
  const bodySize = readU32LE(raw, 0x0c);
  if (magic !== MSG_MAGIC || pad !== 0 || msgSize !== raw.length || hdrSize < MSG_HEADER_SIZE) {
    return fail("BadMagicOrHeader");
  }
  if (bodySize !== KIU_GEM_BODY_SIZE) {
    return fail("BadMessageSize");
  }
  if (hdrSize + bodySize + HMAC_SIZE !== raw.length) {
    return fail("BadMagicOrHeader");
  }

  if (readU32LE(raw, 0x10) !== KIU_CEC_PROGRAM_ID) {
    return fail("BadProgramId");
  }
  const sendMethod = raw[0x35]!;
  const sendCount = raw[0x6c]!;
  const forwardCount = raw[0x6d]!;
  if (sendMethod >= 4 || (sendCount > 1 && forwardCount > 1)) {
    return fail("BadSendMeta");
  }

  // Walk extra headers safely.
  let off = MSG_HEADER_SIZE;
  let ehCount = 0;
  while (off < hdrSize) {
    ehCount += 1;
    if (ehCount > MAX_EXTRA_HEADERS || hdrSize - off < 8) {
      return fail("BadExtraHeader");
    }
    const ehType = readU32LE(raw, off);
    const ehSize = readU32LE(raw, off + 4);
    off += 8;
    const padded = Math.ceil(ehSize / 4) * 4;
    if (padded > hdrSize - off) {
      return fail("BadExtraHeader");
    }
    if (ehType === 2) {
      // Binary 40x40 RGB565 Home Menu icon (3200 B on real KIU).
      if (ehSize > MAX_TYPE2_BYTES) {
        return fail("BadExtraHeader");
      }
    } else if (ehType === 4) {
      // UTF-16LE title string (128 B "Weapon Gem\0..." on real KIU).
      if (ehSize > MAX_TYPE4_BYTES || (ehSize & 1) !== 0) {
        return fail("BadExtraHeader");
      }
      let sawNul = false;
      for (let i = 0; i < ehSize; i += 2) {
        const ch = readU16LE(raw, off + i);
        if (ch === 0) {
          sawNul = true;
        } else if (sawNul || !isSafeUtf16Unit(ch)) {
          return fail("BadExtraHeader");
        }
      }
    } else {
      return fail("BadExtraHeader");
    }
    off += padded;
  }
  if (off !== hdrSize) {
    return fail("BadExtraHeader");
  }

  // Verify HMAC-SHA256 over the 296-byte body only.
  const body = raw.subarray(hdrSize, hdrSize + KIU_GEM_BODY_SIZE);
  const sig = raw.subarray(
    hdrSize + KIU_GEM_BODY_SIZE,
    hdrSize + KIU_GEM_BODY_SIZE + HMAC_SIZE,
  );
  const expectedMac = await hmacSha256(KIU_CEC_HMAC_KEY, body);
  if (!constantTimeEqual(sig, expectedMac)) {
    return fail("BadHmac");
  }

  // Zero-padding invariants.
  for (let i = 0x00; i < 0x0c; i++) {
    if (body[i] !== 0) return fail("NonZeroPadding");
  }
  for (let i = 0x94; i < 0x98; i++) {
    if (body[i] !== 0) return fail("NonZeroPadding");
  }
  for (let i = 0xca; i < 0xd0; i++) {
    if (body[i] !== 0) return fail("NonZeroPadding");
  }

  // Reject forged official gift gem flag (bit 1) and reserved bits.
  if ((body[0xc8]! & ~0x01) !== 0 || body[0xc9]! !== 0) {
    return fail("BadSenderFlags");
  }

  // Mii container [0x0C..0x94].
  const miiCount = readU16LE(body, 0x20);
  if (miiCount > 1) return fail("BadMiiContainer");
  const miiBlob = body.subarray(0x24, 0x94);
  let miiNonZero = false;
  for (let i = 0; i < miiBlob.length; i++) {
    if (miiBlob[i] !== 0) {
      miiNonZero = true;
      break;
    }
  }
  if (miiNonZero) {
    if (
      miiCount !== 1 ||
      body[0x0c] !== 0x43 || // 'C'
      body[0x0d] !== 0x46 || // 'F'
      body[0x0e] !== 0x50 || // 'P'
      body[0x0f] !== 0x42 || // 'B'
      body[0x10] !== 0x01 ||
      body[0x22] !== 0 ||
      body[0x23] !== 0
    ) {
      return fail("BadMiiContainer");
    }
    for (let i = 0x11; i < 0x20; i++) {
      if (body[i] !== 0) return fail("BadMiiContainer");
    }
    const plainMii = miiBlob.subarray(0, 96);
    const expectedTag = await aptWrapTag(
      CFL_WRAP_NONCE_OFFSET,
      CFL_WRAP_NONCE_SIZE,
      plainMii,
    );
    if (!constantTimeEqual(miiBlob.subarray(96, 112), expectedTag)) {
      return fail("BadMiiContainer");
    }
    const crcWant = (plainMii[94]! << 8) | plainMii[95]!;
    if (crc16CcittBe(plainMii.subarray(0, 94)) !== crcWant) {
      return fail("BadMiiContainer");
    }
    // Mii name [0x1A..0x2E] and Creator name [0x48..0x5C].
    for (const [start, end] of [
      [0x1a, 0x2e],
      [0x48, 0x5c],
    ] as const) {
      let sawNul = false;
      for (let i = start; i < end; i += 2) {
        const ch = readU16LE(plainMii, i);
        if (ch === 0) {
          sawNul = true;
        } else if (sawNul || !isSafeUtf16Unit(ch)) {
          return fail("BadMiiContainer");
        }
      }
    }
  } else if (miiCount !== 0) {
    return fail("BadMiiContainer");
  }

  // Sender Name [0x98..0xB8] (16 x UTF-16LE, strictly NUL-terminated).
  let sawNul = false;
  const nameUnits: number[] = [];
  for (let i = 0; i < 16; i++) {
    const ch = readU16LE(body, 0x98 + i * 2);
    if (ch === 0) {
      sawNul = true;
    } else if (sawNul || !isSafeUtf16Unit(ch)) {
      return fail("BadSenderName");
    } else {
      nameUnits.push(ch);
    }
  }
  if (readU16LE(body, 0x98 + 15 * 2) !== 0) {
    return fail("BadSenderName");
  }
  const senderName = String.fromCharCode(...nameUnits);

  // Profile stats (reject -0.0 sign bit too).
  const stat1Bits = readU32LE(body, 0xb8);
  const huntPctBits = readU32LE(body, 0xbc);
  if ((stat1Bits & 0x80000000) !== 0 || (huntPctBits & 0x80000000) !== 0) {
    return fail("BadProfileStat");
  }
  const stat1 = bitsToF32(stat1Bits);
  const huntPct = bitsToF32(huntPctBits);
  const recvCnt = readU32LE(body, 0xc0);
  const recordStat = readU32LE(body, 0xc4);
  if (!Number.isFinite(stat1) || stat1 < 0 || stat1 > 99999.9) {
    return fail("BadProfileStat");
  }
  if (!Number.isFinite(huntPct) || huntPct < 0 || huntPct > 100.0) {
    return fail("BadProfileStat");
  }
  if (recvCnt > MAX_PROFILE_COUNT || recordStat > MAX_PROFILE_COUNT) {
    return fail("BadProfileStat");
  }

  // Weapon struct [0xCC..0xEC]. Real 01.SAV weapons carry high bits [22..31]
  // discarded by KIU on import; canonicalized below.
  const d0 = readU32LE(body, 0xd0);
  const cat = (d0 >>> 10) & 0x1f;
  const idx = (d0 >>> 15) & 0x0f;
  if (cat >= 9 || idx >= 12) {
    return fail("BadWeaponIdentity");
  }
  const weaponId = cat * 12 + idx;

  let sum = Math.fround(0);
  let sawZeroStar = false;
  let rangedStars = 0;
  let meleeStars = 0;
  for (let i = 0; i < 6; i++) {
    const rawStar = readU16LE(body, 0xd4 + i * 2);
    if ((rawStar & 0xff00) !== 0) return fail("BadWeaponStars");
    if (rawStar === 0) {
      sawZeroStar = true;
      continue;
    }
    if (sawZeroStar) return fail("BadWeaponStars");
    if (rawStar >= 1 && rawStar <= 12) {
      rangedStars += 1;
      if (rangedStars > 1) return fail("BadWeaponStars");
    } else if (rawStar >= 17 && rawStar <= 28) {
      meleeStars += 1;
      if (meleeStars > 1) return fail("BadWeaponStars");
    } else {
      return fail("BadWeaponStars");
    }
    const sp = STAR_PARAMS[rawStar]!;
    const cost = bitsToF32(sp.costBits);
    const delta = sp.rank >= 0 ? cost : Math.fround(-Math.fround(cost * Math.fround(0.5)));
    sum = Math.fround(sum + delta);
  }

  let sawZeroMod = false;
  const usedFamilies = new Uint8Array(45);
  const usedGroups = new Uint8Array(16);
  for (let i = 0; i < 6; i++) {
    const rawMod = readU16LE(body, 0xe0 + i * 2);
    if ((rawMod & 0xff00) !== 0) return fail("BadWeaponModifiers");
    if (rawMod === 0) {
      sawZeroMod = true;
      continue;
    }
    if (sawZeroMod || rawMod > 220) return fail("BadWeaponModifiers");
    const sk = SKILL_PARAMS[rawMod]!;
    const fam = sk.family;
    if (fam === 0 || fam >= usedFamilies.length || usedFamilies[fam] !== 0) {
      return fail("BadWeaponModifiers");
    }
    usedFamilies[fam] = 1;
    if (sk.limitGroup >= 0) {
      const g = sk.limitGroup;
      if (g >= usedGroups.length || usedGroups[g] !== 0) {
        return fail("BadWeaponModifiers");
      }
      usedGroups[g] = 1;
      if (isWeaponGroupExcluded(weaponId, g)) {
        return fail("BadWeaponExclusion");
      }
    }
    const cost = bitsToF32(sk.costBits);
    const delta = sk.rank >= 0 ? cost : Math.fround(-Math.fround(cost * Math.fround(0.5)));
    sum = Math.fround(sum + delta);
  }

  const valueFloat = Math.fround(
    Math.fround(100.0) + Math.fround(sum * Math.fround(2.2)),
  );
  const weaponValue = Math.trunc(valueFloat);
  if (weaponValue < 100 || weaponValue > 350) {
    return fail("BadWeaponValue");
  }

  // Occupied flag & aux tail (`body[0xED..0xF0]` is 3-byte alignment padding
  // observed non-zero on real retail KIU Outbox gems; `0xF0..0x124` must be 0).
  if (body[0xec] !== 1) return fail("BadOccupiedOrTail");
  for (let i = 0xf0; i < 0x124; i++) {
    if (body[i] !== 0) return fail("BadOccupiedOrTail");
  }

  // Zero-trust canonicalization (matches Rust byte-for-byte).
  const canonBody = new Uint8Array(KIU_GEM_BODY_SIZE);
  canonBody.set(body);
  canonBody.fill(0, 0x00, 0x0c);
  canonBody.fill(0, 0x94, 0x98);
  canonBody.fill(0, 0xca, 0xd0);
  canonBody[0xc8] = canonBody[0xc8]! & 0x01;
  canonBody[0xc9] = 0;
  if (!miiNonZero) {
    canonBody.fill(0, 0x0c, 0x94);
  }
  writeU32LE(canonBody, 0xd0, canonicalizeWeaponD0(d0));
  canonBody[0xec] = 1;
  canonBody.fill(0, 0xed, 0x124);
  canonBody[0x124] = 0x05;
  canonBody.fill(0, 0x125, 0x128);

  const hashBytes = await sha256Bytes(canonBody.subarray(0x04, 0xec));
  const gemHash = bytesToHex(hashBytes);

  const out = new Uint8Array(CANON_CEC_MSG_SIZE);
  writeU16LE(out, 0x00, MSG_MAGIC);
  writeU32LE(out, 0x04, CANON_CEC_MSG_SIZE);
  writeU32LE(out, 0x08, CANON_HDR_SIZE);
  writeU32LE(out, 0x0c, KIU_GEM_BODY_SIZE);
  writeU32LE(out, 0x10, KIU_CEC_PROGRAM_ID);
  out[0x35] = 3;

  // Type 4 extra header: "Weapon Gem\0" UTF-16LE zero-padded to 128 bytes.
  const eoff = MSG_HEADER_SIZE;
  writeU32LE(out, eoff, 4);
  writeU32LE(out, eoff + 4, 128);
  const titleOff = eoff + 8;
  for (let i = 0; i < CANON_TITLE_UTF16.length; i++) {
    writeU16LE(out, titleOff + i * 2, CANON_TITLE_UTF16[i]!);
  }

  out.set(canonBody, CANON_HDR_SIZE);
  const mac = await hmacSha256(KIU_CEC_HMAC_KEY, canonBody);
  out.set(mac, CANON_HDR_SIZE + KIU_GEM_BODY_SIZE);

  return {
    ok: true,
    gem: {
      canonicalCec: out,
      canonicalB64: base64Encode(out),
      gemHash,
      weaponId,
      weaponName: WEAPON_NAMES[weaponId] ?? "Unknown Weapon",
      weaponValue,
      senderName,
    },
  };
}
