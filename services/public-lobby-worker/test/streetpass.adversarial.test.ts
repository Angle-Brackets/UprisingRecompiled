import { describe, expect, it } from "vitest";
import {
  CANON_CEC_MSG_SIZE,
  CANON_HDR_SIZE,
  CFL_WRAP_NONCE_OFFSET,
  CFL_WRAP_NONCE_SIZE,
  HMAC_SIZE,
  KIU_CEC_HMAC_KEY,
  KIU_CEC_MIN_MSG_SIZE,
  KIU_CEC_PROGRAM_ID,
  KIU_GEM_BODY_SIZE,
  MSG_HEADER_SIZE,
  MSG_MAGIC,
  aptWrapTag,
  base64DecodeStrict,
  base64Encode,
  crc16CcittBe,
  hmacSha256,
  validateAndCanonicalizeGem,
} from "../src/streetpass_validate.js";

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

function writeF32LE(buf: Uint8Array, off: number, val: number): void {
  const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  dv.setFloat32(off, val, true);
}

async function resign(msg: Uint8Array): Promise<Uint8Array> {
  const dv = new DataView(msg.buffer, msg.byteOffset, msg.byteLength);
  const hdr = dv.getUint32(0x08, true);
  const body = dv.getUint32(0x0c, true);
  const mac = await hmacSha256(KIU_CEC_HMAC_KEY, msg.subarray(hdr, hdr + body));
  msg.set(mac, hdr + body);
  return msg;
}

async function buildGem(
  senderName: string,
  weaponId: number,
  stars: number[],
  skills: number[],
  huntPct: number,
): Promise<Uint8Array> {
  const body = new Uint8Array(KIU_GEM_BODY_SIZE);
  for (let i = 0; i < Math.min(15, senderName.length); i++) {
    writeU16LE(body, 0x98 + i * 2, senderName.charCodeAt(i));
  }
  writeF32LE(body, 0xb8, 12.5);
  writeF32LE(body, 0xbc, huntPct);
  writeU32LE(body, 0xc0, 3);
  writeU32LE(body, 0xc4, 42);
  const cat = Math.floor(weaponId / 12);
  const idx = weaponId % 12;
  writeU32LE(body, 0xd0, (cat << 10) | (idx << 15));
  for (let i = 0; i < Math.min(6, stars.length); i++) {
    writeU16LE(body, 0xd4 + i * 2, stars[i]!);
  }
  for (let i = 0; i < Math.min(6, skills.length); i++) {
    writeU16LE(body, 0xe0 + i * 2, skills[i]!);
  }
  body[0xec] = 1;
  body[0x124] = 0x05;

  const msg = new Uint8Array(KIU_CEC_MIN_MSG_SIZE);
  writeU16LE(msg, 0x00, MSG_MAGIC);
  writeU32LE(msg, 0x04, KIU_CEC_MIN_MSG_SIZE);
  writeU32LE(msg, 0x08, MSG_HEADER_SIZE);
  writeU32LE(msg, 0x0c, KIU_GEM_BODY_SIZE);
  writeU32LE(msg, 0x10, KIU_CEC_PROGRAM_ID);
  msg[0x35] = 3;
  msg.set(body, MSG_HEADER_SIZE);
  return resign(msg);
}

describe("StreetPass Weapon Gem validator & canonicalizer", () => {
  it("accepts and canonicalizes a valid gem identically", async () => {
    const raw = await buildGem("Pit", 0, [6, 20], [4, 86, 130], 50.25);
    const res = await validateAndCanonicalizeGem(raw);
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(res.gem.canonicalCec.length).toBe(CANON_CEC_MSG_SIZE);
    expect(res.gem.weaponId).toBe(0);
    expect(res.gem.weaponName).toBe("First Blade");
    expect(res.gem.senderName).toBe("Pit");
    expect(res.gem.weaponValue).toBeGreaterThanOrEqual(100);
    expect(res.gem.weaponValue).toBeLessThanOrEqual(350);

    const second = await validateAndCanonicalizeGem(res.gem.canonicalCec);
    expect(second.ok).toBe(true);
    if (!second.ok) return;
    expect(second.gem.gemHash).toBe(res.gem.gemHash);
    expect(second.gem.canonicalB64).toBe(res.gem.canonicalB64);
  });

  it("rejects outer envelope underflow, oversize, wrong body_size, bad HMAC, and extra headers", async () => {
    const raw = await buildGem("Pit", 0, [6, 20], [4, 86, 130], 50.25);
    expect((await validateAndCanonicalizeGem(raw.subarray(0, 439))).ok).toBe(false);
    expect((await validateAndCanonicalizeGem(new Uint8Array(4096))).ok).toBe(false);

    const under = raw.slice();
    writeU32LE(under, 0x08, 0x6f);
    expect(await validateAndCanonicalizeGem(under)).toEqual({
      ok: false,
      reason: "BadMagicOrHeader",
    });

    const badBody = raw.slice();
    writeU32LE(badBody, 0x0c, 295);
    expect(await validateAndCanonicalizeGem(badBody)).toEqual({
      ok: false,
      reason: "BadMessageSize",
    });

    const badMac = raw.slice();
    badMac[badMac.length - 1]! ^= 1;
    expect(await validateAndCanonicalizeGem(badMac)).toEqual({
      ok: false,
      reason: "BadHmac",
    });

    const badPid = raw.slice();
    writeU32LE(badPid, 0x10, 0x00030100);
    expect(await validateAndCanonicalizeGem(badPid)).toEqual({
      ok: false,
      reason: "BadProgramId",
    });

    // 17 extra headers overflow nn::cec's fixed 16-slot array.
    const ehLen = 17 * 8;
    const hdrSz = MSG_HEADER_SIZE + ehLen;
    const msg = new Uint8Array(hdrSz + KIU_GEM_BODY_SIZE + HMAC_SIZE);
    msg.set(raw.subarray(0, MSG_HEADER_SIZE), 0);
    writeU32LE(msg, 0x04, msg.length);
    writeU32LE(msg, 0x08, hdrSz);
    for (let i = 0; i < 17; i++) {
      writeU32LE(msg, MSG_HEADER_SIZE + i * 8, 4);
    }
    msg.set(raw.subarray(MSG_HEADER_SIZE, MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE), hdrSz);
    await resign(msg);
    expect(await validateAndCanonicalizeGem(msg)).toEqual({
      ok: false,
      reason: "BadExtraHeader",
    });
  });

  it("rejects swprintf 1e30f stack overflow, MSBT 0x000E, missing NUL, forged gift flag, and bad Mii", async () => {
    const raw = await buildGem("Pit", 0, [6, 20], [4, 86, 130], 50.25);

    for (const badFloat of [1e30, Number.NaN, Number.POSITIVE_INFINITY, -0.5, 100.1]) {
      const m = raw.slice();
      writeF32LE(m, MSG_HEADER_SIZE + 0xbc, badFloat);
      await resign(m);
      expect(await validateAndCanonicalizeGem(m)).toEqual({
        ok: false,
        reason: "BadProfileStat",
      });
    }

    for (const badUnit of [0x000e, 0x000f, 0x0001, 0x007f, 0xd800, 0xffff]) {
      const m = raw.slice();
      writeU16LE(m, MSG_HEADER_SIZE + 0x98, badUnit);
      await resign(m);
      expect(await validateAndCanonicalizeGem(m)).toEqual({
        ok: false,
        reason: "BadSenderName",
      });
    }

    // Missing NUL terminator.
    const noNul = raw.slice();
    for (let i = 0; i < 16; i++) {
      writeU16LE(noNul, MSG_HEADER_SIZE + 0x98 + i * 2, 0x41);
    }
    await resign(noNul);
    expect(await validateAndCanonicalizeGem(noNul)).toEqual({
      ok: false,
      reason: "BadSenderName",
    });

    // Forged official gift gem (body[0xC8] = 0x02).
    const gift = raw.slice();
    gift[MSG_HEADER_SIZE + 0xc8] = 0x02;
    await resign(gift);
    expect(await validateAndCanonicalizeGem(gift)).toEqual({
      ok: false,
      reason: "BadSenderFlags",
    });

    // Valid wrapped Mii (with CFPB header) passes; bad header, CRC, or 0x000E rejected.
    const plainMii = new Uint8Array(96);
    writeU16LE(plainMii, 0x1a, 0x4d);
    const crc = crc16CcittBe(plainMii.subarray(0, 94));
    plainMii[94] = (crc >>> 8) & 0xff;
    plainMii[95] = crc & 0xff;
    const tag = await aptWrapTag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, plainMii);
    const withMii = raw.slice();
    withMii.set([0x43, 0x46, 0x50, 0x42, 0x01], MSG_HEADER_SIZE + 0x0c);
    writeU16LE(withMii, MSG_HEADER_SIZE + 0x20, 1);
    withMii.set(plainMii, MSG_HEADER_SIZE + 0x24);
    withMii.set(tag, MSG_HEADER_SIZE + 0x84);
    await resign(withMii);
    expect((await validateAndCanonicalizeGem(withMii)).ok).toBe(true);

    const badHdr = withMii.slice();
    badHdr[MSG_HEADER_SIZE + 0x0c] = 0x58;
    await resign(badHdr);
    expect(await validateAndCanonicalizeGem(badHdr)).toEqual({
      ok: false,
      reason: "BadMiiContainer",
    });

    const badMask = withMii.slice();
    badMask[MSG_HEADER_SIZE + 0x10] = 0x00;
    await resign(badMask);
    expect(await validateAndCanonicalizeGem(badMask)).toEqual({
      ok: false,
      reason: "BadMiiContainer",
    });

    const creatorEvil = plainMii.slice();
    writeU16LE(creatorEvil, 0x48, 0x000e);
    const ccrc = crc16CcittBe(creatorEvil.subarray(0, 94));
    creatorEvil[94] = (ccrc >>> 8) & 0xff;
    creatorEvil[95] = ccrc & 0xff;
    const ctag = await aptWrapTag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, creatorEvil);
    const badCreator = withMii.slice();
    badCreator.set(creatorEvil, MSG_HEADER_SIZE + 0x24);
    badCreator.set(ctag, MSG_HEADER_SIZE + 0x84);
    await resign(badCreator);
    expect(await validateAndCanonicalizeGem(badCreator)).toEqual({
      ok: false,
      reason: "BadMiiContainer",
    });

    const badMii = withMii.slice();
    badMii[MSG_HEADER_SIZE + 0x85]! ^= 0xff;
    await resign(badMii);
    expect(await validateAndCanonicalizeGem(badMii)).toEqual({
      ok: false,
      reason: "BadMiiContainer",
    });
  });

  it("rejects OOB skills/stars, dup grp=-1 mods, exclusions, over-value, and sub-100 negative value", async () => {
    expect(await validateAndCanonicalizeGem(await buildGem("Hax", 0, [1], [221], 10))).toEqual({
      ok: false,
      reason: "BadWeaponModifiers",
    });
    for (const s of [13, 16, 29, 32, 33, 255]) {
      expect(await validateAndCanonicalizeGem(await buildGem("Hax", 0, [s], [], 10))).toEqual({
        ok: false,
        reason: "BadWeaponStars",
      });
    }
    expect(
      await validateAndCanonicalizeGem(await buildGem("Hax", 0, [], [58, 58, 58, 58, 58, 58], 0)),
    ).toEqual({ ok: false, reason: "BadWeaponModifiers" });
    expect(
      await validateAndCanonicalizeGem(await buildGem("Hax", 0, [], [179, 182], 0)),
    ).toEqual({ ok: false, reason: "BadWeaponModifiers" });
    expect(await validateAndCanonicalizeGem(await buildGem("Hax", 71, [], [179], 0))).toEqual({
      ok: false,
      reason: "BadWeaponExclusion",
    });
    expect(await validateAndCanonicalizeGem(await buildGem("Hax", 60, [], [25], 0))).toEqual({
      ok: false,
      reason: "BadWeaponExclusion",
    });
    expect(
      await validateAndCanonicalizeGem(
        await buildGem("Hax", 0, [12, 28], [134, 68, 64, 74, 86, 187], 0),
      ),
    ).toEqual({ ok: false, reason: "BadWeaponValue" });
    expect(
      await validateAndCanonicalizeGem(await buildGem("Hax", 0, [], [138, 90, 78], 0)),
    ).toEqual({ ok: false, reason: "BadWeaponValue" });
  });

  it("accepts real 01.SAV d0 high bits and rejects C1, BiDi, and -0.0", async () => {
    const raw = await buildGem("Pit", 0, [6, 20], [4, 86, 130], 50.25);
    const real = raw.slice();
    const realD0 = (0x82840c00 | (1 << 19) | 0x0001) >>> 0;
    writeU32LE(real, MSG_HEADER_SIZE + 0xd0, realD0);
    await resign(real);
    const ok = await validateAndCanonicalizeGem(real);
    expect(ok.ok).toBe(true);
    if (ok.ok) {
      const dv = new DataView(
        ok.gem.canonicalCec.buffer,
        ok.gem.canonicalCec.byteOffset,
        ok.gem.canonicalCec.byteLength,
      );
      const canonD0 = dv.getUint32(CANON_HDR_SIZE + 0xd0, true);
      expect(canonD0 & ~0x003ffc00).toBe(0);
      expect((canonD0 >>> 19) & 1).toBe(1);
      expect((canonD0 >>> 20) & 1).toBe(1);
    }

    // Forged gem with bit19=0 and bit20=0 must canonicalize with both bit19=1 and bit20=1.
    const noGemBits = raw.slice();
    writeU32LE(noGemBits, MSG_HEADER_SIZE + 0xd0, 0x00000c00);
    await resign(noGemBits);
    const noGemOk = await validateAndCanonicalizeGem(noGemBits);
    expect(noGemOk.ok).toBe(true);
    if (noGemOk.ok) {
      const dv = new DataView(
        noGemOk.gem.canonicalCec.buffer,
        noGemOk.gem.canonicalCec.byteOffset,
        noGemOk.gem.canonicalCec.byteLength,
      );
      const canonD0 = dv.getUint32(CANON_HDR_SIZE + 0xd0, true);
      expect((canonD0 >>> 19) & 1).toBe(1);
      expect((canonD0 >>> 20) & 1).toBe(1);
    }

    // Real retail KIU shape: EH type 2 (3200B binary icon) + EH type 4 (128B UTF-16 title)
    // + body[0xED..0xEF]=[0xF8,0xF2] + body[0x124]=0x0D passes & strips to 576B.
    const hdrSz = MSG_HEADER_SIZE + (8 + 3200) + (8 + 128);
    const rk = new Uint8Array(hdrSz + KIU_GEM_BODY_SIZE + HMAC_SIZE);
    rk.set(raw.subarray(0, MSG_HEADER_SIZE), 0);
    writeU32LE(rk, 0x04, rk.length);
    writeU32LE(rk, 0x08, hdrSz);
    rk[0x6c] = 0xff;
    rk[0x6d] = 1;
    let p = MSG_HEADER_SIZE;
    writeU32LE(rk, p, 2);
    writeU32LE(rk, p + 4, 3200);
    rk.fill(0xee, p + 8, p + 8 + 3200);
    p += 8 + 3200;
    writeU32LE(rk, p, 4);
    writeU32LE(rk, p + 4, 128);
    const title = "Weapon Gem\0";
    for (let i = 0; i < title.length; i++) {
      writeU16LE(rk, p + 8 + i * 2, title.charCodeAt(i));
    }
    rk.set(raw.subarray(MSG_HEADER_SIZE, MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE), hdrSz);
    rk[hdrSz + 0xed] = 0xf8;
    rk[hdrSz + 0xee] = 0xf2;
    rk[hdrSz + 0x124] = 0x0d;
    await resign(rk);
    const rkv = await validateAndCanonicalizeGem(rk);
    expect(rkv.ok).toBe(true);
    if (rkv.ok) {
      expect(rkv.gem.canonicalCec.length).toBe(CANON_CEC_MSG_SIZE);
      expect(rkv.gem.canonicalCec[CANON_HDR_SIZE + 0xed]).toBe(0);
      expect(rkv.gem.canonicalCec[CANON_HDR_SIZE + 0x124]).toBe(0x05);
    }

    // Type-4 UTF-16 title containing MSBT 0x000E rejected.
    const badHdrSz = MSG_HEADER_SIZE + 12;
    const bt = new Uint8Array(badHdrSz + KIU_GEM_BODY_SIZE + HMAC_SIZE);
    bt.set(raw.subarray(0, MSG_HEADER_SIZE), 0);
    writeU32LE(bt, 0x04, bt.length);
    writeU32LE(bt, 0x08, badHdrSz);
    writeU32LE(bt, MSG_HEADER_SIZE, 4);
    writeU32LE(bt, MSG_HEADER_SIZE + 4, 4);
    writeU16LE(bt, MSG_HEADER_SIZE + 8, 0x000e);
    bt.set(raw.subarray(MSG_HEADER_SIZE, MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE), badHdrSz);
    await resign(bt);
    expect(await validateAndCanonicalizeGem(bt)).toEqual({
      ok: false,
      reason: "BadExtraHeader",
    });

    for (const badUnit of [0x0085, 0x061c, 0x200e, 0x202e, 0x2066]) {
      const m = raw.slice();
      writeU16LE(m, MSG_HEADER_SIZE + 0x98, badUnit);
      await resign(m);
      expect(await validateAndCanonicalizeGem(m)).toEqual({
        ok: false,
        reason: "BadSenderName",
      });
    }

    for (const off of [0xb8, 0xbc]) {
      const m = raw.slice();
      writeU32LE(m, MSG_HEADER_SIZE + off, 0x80000000);
      await resign(m);
      expect(await validateAndCanonicalizeGem(m)).toEqual({
        ok: false,
        reason: "BadProfileStat",
      });
    }
  });

  it("matches Rust cross-language golden parity vector byte-for-byte", async () => {
    const raw = await buildGem("Pit", 0, [6, 20], [4, 86, 130], 50.25);
    const realD0 = (0x82840000 | (1 << 19) | 0x0001) >>> 0;
    writeU32LE(raw, MSG_HEADER_SIZE + 0xd0, realD0);
    const plainMii = new Uint8Array(96);
    writeU16LE(plainMii, 0x1a, 0x4d);
    const crc = crc16CcittBe(plainMii.subarray(0, 94));
    plainMii[94] = (crc >>> 8) & 0xff;
    plainMii[95] = crc & 0xff;
    const tag = await aptWrapTag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, plainMii);
    raw.set([0x43, 0x46, 0x50, 0x42, 0x01], MSG_HEADER_SIZE + 0x0c);
    writeU16LE(raw, MSG_HEADER_SIZE + 0x20, 1);
    raw.set(plainMii, MSG_HEADER_SIZE + 0x24);
    raw.set(tag, MSG_HEADER_SIZE + 0x84);
    await resign(raw);

    const res = await validateAndCanonicalizeGem(raw);
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(res.gem.gemHash).toBe(
      "bcba5cfc5f3c32cd6ab5fcc9683ec8a9f24a37ca13993720cf7c1109be806be6",
    );
    expect(res.gem.canonicalB64).toBe(
      "YGAAAEACAAD4AAAAKAEAAAAAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAACAAAAAVwBlAGEAcABvAG4AIABHAGUAbQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABDRlBCAQAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE0AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAASrzzwS75vs3ZrMPoqP5SG7IDAAAAAFAAaQB0AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABIQQAASUIDAAAAKgAAAAAAAAAAAAAAAAAcAAYAFAAAAAAAAAAAAAQAVgCCAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABQAAABMnmVu/ucfRR/uXBZ/1E+7OmvaLtnqkouBoxlaUCFdW",
    );
  });

  it("enforces strict RFC 4648 base64 decoding", () => {
    const sample = new Uint8Array([1, 2, 3, 4, 250, 251, 252]);
    const enc = base64Encode(sample);
    expect(base64DecodeStrict(enc)).toEqual(sample);
    expect(base64DecodeStrict("AB==")).toBeNull();
    expect(base64DecodeStrict("ab cd")).toBeNull();
    expect(base64DecodeStrict("abc")).toBeNull();
  });
});
