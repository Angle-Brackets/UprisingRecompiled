import { describe, expect, it } from "vitest";
import {
  BROADCAST_MAC,
  FRAME_CLIENT_BATCH,
  FRAME_SERVER_PACKET,
  MAX_BATCH_COUNT,
  MAX_FRAME_BYTES,
  MAX_PAYLOAD_BYTES,
  PROTOCOL_VERSION,
  constantTimeEqual,
  decodeClientBatch,
  decodeServerPacket,
  encodeClientBatch,
  encodeServerPacket,
  generateRoomId,
  hashPassword,
  isBroadcastMac,
  isValidRoomId,
  macEquals,
  makeVirtualMac,
  parseMacAddress,
  resolveRegion,
  sanitizeChat,
  sanitizeDescription,
  sanitizeGame,
  sanitizeMaxPlayers,
  sanitizeNickname,
  sanitizePassword,
  sanitizeRoomName,
  verifyPassword,
} from "../src/protocol.js";

describe("protocol constants & region resolution", () => {
  it("uses protocol version 2", () => {
    expect(PROTOCOL_VERSION).toBe(2);
  });

  it("maps explicit region codes", () => {
    expect(resolveRegion("wnam")).toEqual({
      region: "wnam",
      regionLabel: "NA-West",
    });
    expect(resolveRegion("ENAM")).toEqual({
      region: "enam",
      regionLabel: "NA-East",
    });
    expect(resolveRegion("sam")).toEqual({
      region: "sam",
      regionLabel: "South America",
    });
    expect(resolveRegion(" weur ")).toEqual({
      region: "weur",
      regionLabel: "EU-West",
    });
    expect(resolveRegion("eeur")).toEqual({
      region: "eeur",
      regionLabel: "EU-East",
    });
    expect(resolveRegion("me")).toEqual({
      region: "me",
      regionLabel: "Middle East",
    });
    expect(resolveRegion("afr")).toEqual({
      region: "afr",
      regionLabel: "Africa",
    });
    expect(resolveRegion("apac")).toEqual({
      region: "apac",
      regionLabel: "APAC",
    });
    expect(resolveRegion("apac-ne")).toEqual({
      region: "apac-ne",
      regionLabel: "Asia-NE",
    });
    expect(resolveRegion("apac-se")).toEqual({
      region: "apac-se",
      regionLabel: "Asia-SE",
    });
    expect(resolveRegion("oc")).toEqual({
      region: "oc",
      regionLabel: "Oceania",
    });
  });

  it("resolves auto region from cf geo hints", () => {
    expect(resolveRegion("auto", { continent: "EU", longitude: "2.35" })).toEqual({
      region: "weur",
      regionLabel: "EU-West",
    });
    expect(resolveRegion("auto", { continent: "EU", longitude: "21.0" })).toEqual({
      region: "eeur",
      regionLabel: "EU-East",
    });
    expect(resolveRegion("auto", { continent: "AF" })).toEqual({
      region: "afr",
      regionLabel: "Africa",
    });
    expect(resolveRegion("auto", { continent: "AS", country: "JP" })).toEqual({
      region: "apac-ne",
      regionLabel: "Asia-NE",
    });
    expect(resolveRegion("auto", { continent: "AS", country: "SG" })).toEqual({
      region: "apac-se",
      regionLabel: "Asia-SE",
    });
    expect(resolveRegion("auto", { continent: "AS", country: "AE" })).toEqual({
      region: "me",
      regionLabel: "Middle East",
    });
    expect(resolveRegion("auto", { continent: "AS" })).toEqual({
      region: "apac",
      regionLabel: "APAC",
    });
    expect(resolveRegion("auto", { continent: "OC" })).toEqual({
      region: "oc",
      regionLabel: "Oceania",
    });
    expect(
      resolveRegion("auto", { continent: "NA", longitude: "-122.4" }),
    ).toEqual({
      region: "wnam",
      regionLabel: "NA-West",
    });
    expect(
      resolveRegion("auto", { continent: "NA", longitude: "-74.0" }),
    ).toEqual({
      region: "enam",
      regionLabel: "NA-East",
    });
    expect(
      resolveRegion("auto", { continent: "SA", longitude: -46.6 }),
    ).toEqual({
      region: "sam",
      regionLabel: "South America",
    });
    expect(resolveRegion("auto", { continent: "NA" })).toEqual({
      region: "enam",
      regionLabel: "NA-East",
    });
    expect(resolveRegion(undefined, undefined)).toEqual({
      region: "enam",
      regionLabel: "NA-East",
    });
  });
});

describe("sanitization helpers", () => {
  it("sanitizes room names with fallback and 40-char limit", () => {
    expect(sanitizeRoomName("")).toBe("Kid Icarus Room");
    expect(sanitizeRoomName("   \n\t  ")).toBe("Kid Icarus Room");
    expect(sanitizeRoomName(null)).toBe("Kid Icarus Room");
    expect(sanitizeRoomName("  Light vs Dark\x00!  ")).toBe("Light vs Dark!");
    expect(sanitizeRoomName("A".repeat(60))).toBe("A".repeat(40));
    expect(Array.from(sanitizeRoomName("🎮".repeat(50))).length).toBe(40);
  });

  it("sanitizes description up to 120 chars", () => {
    expect(sanitizeDescription(undefined)).toBe("");
    expect(sanitizeDescription("  Hello\nWorld  ")).toBe("Hello World");
    expect(sanitizeDescription("x".repeat(200))).toBe("x".repeat(120));
  });

  it("sanitizes nickname with fallback, reserved-name block, BiDi stripping, and 16-char limit", () => {
    expect(sanitizeNickname("")).toBe("Player");
    expect(sanitizeNickname("   ")).toBe("Player");
    expect(sanitizeNickname("  Pit  ")).toBe("Pit");
    expect(sanitizeNickname("PalutenaChampion999")).toBe("PalutenaChampion");
    expect(sanitizeNickname("Room")).toBe("Player");
    expect(sanitizeNickname("system")).toBe("Player");
    expect(sanitizeNickname("* Admin")).toBe("Admin");
    expect(sanitizeNickname("P\u200Bi\u202Et")).toBe("Pit");
  });

  it("sanitizes game title up to 128 chars", () => {
    expect(sanitizeGame(123)).toBe("");
    expect(sanitizeGame("Kid Icarus: Uprising")).toBe("Kid Icarus: Uprising");
    expect(sanitizeGame("G".repeat(200))).toBe("G".repeat(128));
  });

  it("sanitizes chat up to 200 chars and rejects empty", () => {
    expect(sanitizeChat("")).toBeNull();
    expect(sanitizeChat("   \r\n\t  ")).toBeNull();
    expect(sanitizeChat("\x00\x07")).toBeNull();
    expect(sanitizeChat("  gg!  ")).toBe("gg!");
    expect(sanitizeChat("c".repeat(250))).toBe("c".repeat(200));
  });

  it("preserves whitespace in passwords and caps at 64 chars", () => {
    expect(sanitizePassword("  secret  ")).toBe("  secret  ");
    expect(sanitizePassword("p".repeat(100))).toBe("p".repeat(64));
    expect(sanitizePassword(undefined)).toBe("");
  });

  it("clamps max_players to 2..=6", () => {
    expect(sanitizeMaxPlayers(undefined)).toBe(6);
    expect(sanitizeMaxPlayers("bad")).toBe(6);
    expect(sanitizeMaxPlayers(1)).toBe(2);
    expect(sanitizeMaxPlayers(-5)).toBe(2);
    expect(sanitizeMaxPlayers(4.9)).toBe(4);
    expect(sanitizeMaxPlayers(99)).toBe(6);
    expect(sanitizeMaxPlayers(6, 4)).toBe(4);
  });
});

describe("password hashing & constant-time compare", () => {
  it("hashes with random 16-byte hex salt and verifies correctly", async () => {
    const first = await hashPassword("hunter2");
    const second = await hashPassword("hunter2");

    expect(first.salt).toMatch(/^[0-9a-f]{32}$/);
    expect(first.hash).toMatch(/^[0-9a-f]{64}$/);
    expect(first.salt).not.toBe(second.salt);
    expect(first.hash).not.toBe(second.hash);

    expect(await verifyPassword("hunter2", first.salt, first.hash)).toBe(true);
    expect(await verifyPassword("hunter3", first.salt, first.hash)).toBe(false);
    expect(await verifyPassword("hunter2", second.salt, first.hash)).toBe(false);
  });

  it("compares strings in constant time", () => {
    expect(constantTimeEqual("abc123", "abc123")).toBe(true);
    expect(constantTimeEqual("abc123", "abc124")).toBe(false);
    expect(constantTimeEqual("abc123", "abc12")).toBe(false);
    expect(constantTimeEqual("", "")).toBe(true);
  });
});

describe("MAC & room ID helpers", () => {
  it("generates valid room IDs", () => {
    const id = generateRoomId();
    expect(isValidRoomId(id)).toBe(true);
    expect(isValidRoomId("rm_0123456789abcdef")).toBe(true);
    expect(isValidRoomId("rm_0123456789abcde")).toBe(false);
    expect(isValidRoomId("rm_0123456789ABCDEF")).toBe(false);
    expect(isValidRoomId("../etc/passwd")).toBe(false);
  });

  it("generates virtual MACs and detects broadcast", () => {
    const mac1 = makeVirtualMac(1);
    const mac6 = makeVirtualMac(6);
    expect(mac1).toEqual([0x02, 0x5a, 0x4b, 0x00, 0x00, 1]);
    expect(mac6).toEqual([0x02, 0x5a, 0x4b, 0x00, 0x00, 6]);
    expect(() => makeVirtualMac(0)).toThrow();
    expect(() => makeVirtualMac(7)).toThrow();
    expect(isBroadcastMac(BROADCAST_MAC)).toBe(true);
    expect(isBroadcastMac(mac1)).toBe(false);
    expect(macEquals(mac1, new Uint8Array(mac1))).toBe(true);
    expect(macEquals(mac1, mac6)).toBe(false);
  });
});

describe("binary framing (0x01 client batch & 0x02 server packet)", () => {
  it("round-trips multi-entry 0x01 client batches including 0-byte payloads", () => {
    const mac2 = makeVirtualMac(2);
    const p1 = new Uint8Array([1, 2, 3, 4, 5]);
    const p2 = new Uint8Array([]);
    const p3 = new Uint8Array(300).fill(0xab);

    const frame = encodeClientBatch([
      { destMac: BROADCAST_MAC, payload: p1 },
      { destMac: mac2, payload: p2 },
      { destMac: mac2, payload: p3 },
    ]);

    expect(frame[0]).toBe(FRAME_CLIENT_BATCH);
    expect(frame[1]).toBe(3);

    const decoded = decodeClientBatch(frame);
    expect(decoded).not.toBeNull();
    expect(decoded).toHaveLength(3);
    expect(Array.from(decoded![0].destMac)).toEqual(Array.from(BROADCAST_MAC));
    expect(Array.from(decoded![0].payload)).toEqual([1, 2, 3, 4, 5]);
    expect(Array.from(decoded![1].destMac)).toEqual(mac2);
    expect(decoded![1].payload.byteLength).toBe(0);
    expect(decoded![2].payload.byteLength).toBe(300);
    expect(decoded![2].payload[299]).toBe(0xab);
  });

  it("rejects invalid 0x01 frames: wrong type, count 0 or >64, truncated, oversized, trailing garbage", () => {
    // Too short
    expect(decodeClientBatch(new Uint8Array([]))).toBeNull();
    expect(decodeClientBatch(new Uint8Array([0x01]))).toBeNull();

    // Wrong frame type
    expect(decodeClientBatch(new Uint8Array([0x02, 1, 0, 0, 0, 0, 0, 0, 0, 0]))).toBeNull();

    // Count 0
    expect(decodeClientBatch(new Uint8Array([0x01, 0]))).toBeNull();

    // Count > 64
    expect(decodeClientBatch(new Uint8Array([0x01, MAX_BATCH_COUNT + 1]))).toBeNull();

    // Truncated entry header
    expect(decodeClientBatch(new Uint8Array([0x01, 1, 1, 2, 3]))).toBeNull();

    // Truncated payload (declares len=5, only 3 bytes follow)
    expect(
      decodeClientBatch(
        new Uint8Array([0x01, 1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 5, 0, 1, 2, 3]),
      ),
    ).toBeNull();

    // Trailing garbage byte
    const valid = encodeClientBatch([
      { destMac: BROADCAST_MAC, payload: new Uint8Array([9, 8]) },
    ]);
    const withGarbage = new Uint8Array(valid.length + 1);
    withGarbage.set(valid);
    withGarbage[valid.length] = 0x99;
    expect(decodeClientBatch(withGarbage)).toBeNull();

    // Entry payload len > 65000 (even if frame <= 65536)
    const oversizedPayload = new Uint8Array(2 + 8 + MAX_PAYLOAD_BYTES + 1);
    oversizedPayload[0] = FRAME_CLIENT_BATCH;
    oversizedPayload[1] = 1;
    const badLen = MAX_PAYLOAD_BYTES + 1;
    oversizedPayload[8] = badLen & 0xff;
    oversizedPayload[9] = (badLen >> 8) & 0xff;
    expect(decodeClientBatch(oversizedPayload)).toBeNull();

    // Total frame > 65536
    const tooBig = new Uint8Array(MAX_FRAME_BYTES + 1);
    tooBig[0] = FRAME_CLIENT_BATCH;
    tooBig[1] = 1;
    expect(decodeClientBatch(tooBig)).toBeNull();
  });

  it("round-trips 0x02 server packets and rejects malformed ones", () => {
    const srcMac = makeVirtualMac(3);
    const payload = new Uint8Array([0xde, 0xad, 0xbe, 0xef]);
    const encoded = encodeServerPacket(srcMac, payload);

    expect(encoded[0]).toBe(FRAME_SERVER_PACKET);
    expect(encoded.byteLength).toBe(1 + 6 + 2 + 4);
    expect(encoded[7]).toBe(4);
    expect(encoded[8]).toBe(0);

    const decoded = decodeServerPacket(encoded);
    expect(decoded).not.toBeNull();
    expect(Array.from(decoded!.srcMac)).toEqual(srcMac);
    expect(Array.from(decoded!.payload)).toEqual([0xde, 0xad, 0xbe, 0xef]);

    // Trailing byte rejected
    const bad = new Uint8Array(encoded.length + 1);
    bad.set(encoded);
    expect(decodeServerPacket(bad)).toBeNull();
  });

  it("parses valid 6-byte MAC arrays and rejects malformed ones", () => {
    expect(parseMacAddress([0x02, 0x5a, 0x4b, 0, 0, 2])).toEqual([
      0x02, 0x5a, 0x4b, 0, 0, 2,
    ]);
    expect(parseMacAddress([0, 0, 0, 0, 0])).toBeNull();
    expect(parseMacAddress([0, 0, 0, 0, 0, 256])).toBeNull();
    expect(parseMacAddress([0, 0, 0, 0, 0, -1])).toBeNull();
    expect(parseMacAddress([0, 0, 0, 0, 0, 1.5])).toBeNull();
    expect(parseMacAddress("02:5a:4b:00:00:02")).toBeNull();
    expect(parseMacAddress(null)).toBeNull();
  });
});
