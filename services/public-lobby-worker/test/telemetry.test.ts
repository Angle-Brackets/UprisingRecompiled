import { describe, expect, it } from "vitest";
import {
  MATCH_MIN_DURATION_MS,
  MATCH_QUIET_GAP_MS,
  createInitialTelemetryState,
  emitClientConnectMetric,
  emitPingSampleMetric,
  emitRoomClosedMetric,
  recordPeerJoin,
  recordRelayedBatch,
  sanitizeColo,
  sanitizeRttMs,
} from "../src/telemetry.js";
import type {
  AnalyticsEngineDataPoint,
  AnalyticsEngineDataset,
  RoomConfig,
} from "../src/types.js";

function makeMockAnalytics(): {
  dataset: AnalyticsEngineDataset;
  points: AnalyticsEngineDataPoint[];
} {
  const points: AnalyticsEngineDataPoint[] = [];
  return {
    dataset: {
      writeDataPoint(event?: AnalyticsEngineDataPoint) {
        if (event) {
          points.push(event);
        }
      },
    },
    points,
  };
}

describe("telemetry sanitization", () => {
  it("normalizes edge colos and falls back to UNK", () => {
    expect(sanitizeColo("sea")).toBe("SEA");
    expect(sanitizeColo(" IAD ")).toBe("IAD");
    expect(sanitizeColo("")).toBe("UNK");
    expect(sanitizeColo(null)).toBe("UNK");
    expect(sanitizeColo("too-long-colo-name")).toBe("UNK");
  });

  it("validates RTT bounds and rejects bogus values", () => {
    expect(sanitizeRttMs(0)).toBe(0);
    expect(sanitizeRttMs(42.6)).toBe(43);
    expect(sanitizeRttMs(10_000)).toBe(10_000);
    expect(sanitizeRttMs(-1)).toBeNull();
    expect(sanitizeRttMs(10_001)).toBeNull();
    expect(sanitizeRttMs(Number.NaN)).toBeNull();
    expect(sanitizeRttMs(Number.POSITIVE_INFINITY)).toBeNull();
    expect(sanitizeRttMs("45")).toBeNull();
  });
});

describe("match burst detector", () => {
  it("counts distinct sustained high-rate bursts separated by lobby gaps", () => {
    const state = createInitialTelemetryState("iad");
    recordPeerJoin(state, 1);
    recordPeerJoin(state, 2);
    recordPeerJoin(state, 3);
    expect(state.peak_players).toBe(3);
    expect(state.total_joins).toBe(3);

    const t0 = 1_700_000_000_000;

    // Low-rate lobby traffic (< 10 pkt/s) should never trigger a match.
    for (let s = 0; s < 120; s++) {
      recordRelayedBatch(state, 4, 400, t0 + s * 1000);
    }
    expect(state.matches_played).toBe(0);
    expect(state.multi_active_ms).toBe(0);

    // Match 1: 60 seconds of 20 pkt/s combat traffic.
    const m1Start = t0 + 130_000;
    for (let s = 0; s < 60; s++) {
      recordRelayedBatch(state, 20, 2000, m1Start + s * 1000);
    }
    expect(state.matches_played).toBe(1);
    expect(state.multi_active_ms).toBeGreaterThanOrEqual(MATCH_MIN_DURATION_MS);

    // 25s quiet podium/lobby gap (> MATCH_QUIET_GAP_MS).
    const m2Start = m1Start + 60_000 + MATCH_QUIET_GAP_MS + 5_000;

    // Short 20s burst shouldn't count as a match.
    for (let s = 0; s < 20; s++) {
      recordRelayedBatch(state, 15, 1500, m2Start + s * 1000);
    }
    expect(state.matches_played).toBe(1);

    // Quiet gap, then Match 2: 50s of 15 pkt/s traffic -> counts as 2nd match.
    const m3Start = m2Start + 20_000 + MATCH_QUIET_GAP_MS + 5_000;
    for (let s = 0; s < 50; s++) {
      recordRelayedBatch(state, 15, 1500, m3Start + s * 1000);
    }
    expect(state.matches_played).toBe(2);
  });
});

describe("Analytics Engine emitters", () => {
  it("emits zero-PII client_connect, ping_sample, and room_closed events", () => {
    const { dataset, points } = makeMockAnalytics();

    emitClientConnectMetric(dataset, {
      region: "enam",
      unlisted: false,
      clientColo: "sea",
      hostColo: "iad",
      tcpRttMs: 64,
      playerCount: 2,
    });
    // Missing TCP RTT is skipped cleanly.
    emitClientConnectMetric(dataset, {
      region: "enam",
      unlisted: false,
      clientColo: "sea",
      hostColo: "iad",
      tcpRttMs: null,
      playerCount: 2,
    });

    emitPingSampleMetric(dataset, {
      region: "wnam",
      unlisted: true,
      clientColo: "sjc",
      hostColo: "sea",
      wsRttMs: 38,
      playerCount: 4,
    });

    const stats = createInitialTelemetryState("iad");
    recordPeerJoin(stats, 1);
    recordPeerJoin(stats, 2);
    stats.matches_played = 3;
    stats.multi_active_ms = 600_000;
    stats.relayed_packets = 12_345;
    stats.relayed_bytes = 987_654;

    const cfg: RoomConfig = {
      id: "rm_secret",
      name: "Secret Room Name",
      description: "Do not log",
      region: "enam",
      region_label: "NA-East",
      max_players: 6,
      password_salt: "s",
      password_hash: "h",
      has_password: true,
      host_nickname: "PlayerNick",
      unlisted: false,
      host_colo: "IAD",
      created_at: 1_000_000,
      active: false,
      had_player: true,
      stats,
    };

    emitRoomClosedMetric(dataset, cfg, "empty", 1_900_000);

    expect(points).toHaveLength(3);
    expect(points[0]).toEqual({
      blobs: ["client_connect", "enam", "public", "SEA", "IAD"],
      doubles: [64, 2],
      indexes: ["enam"],
    });
    expect(points[1]).toEqual({
      blobs: ["ping_sample", "wnam", "unlisted", "SJC", "SEA"],
      doubles: [38, 4],
      indexes: ["wnam"],
    });
    expect(points[2]).toEqual({
      blobs: ["room_closed", "enam", "public", "IAD", "empty"],
      doubles: [900, 2, 2, 3, 600, 12_345, 987_654],
      indexes: ["enam"],
    });

    // Verify no PII (room id, room name, nickname) appears anywhere in emitted events.
    const serialized = JSON.stringify(points);
    expect(serialized).not.toContain("rm_secret");
    expect(serialized).not.toContain("Secret Room Name");
    expect(serialized).not.toContain("PlayerNick");
  });
});
