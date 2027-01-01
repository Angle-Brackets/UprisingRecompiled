import type {
  AnalyticsEngineDataset,
  RoomConfig,
  RoomTelemetryState,
} from "./types.js";

/** Minimum sustained relayed packet rate (packets/sec with >=2 peers) to treat as active gameplay. */
export const MATCH_MIN_PACKETS_PER_SEC = 10;
/** Minimum sustained duration (ms) of active multi-player packet flow to count as a match. */
export const MATCH_MIN_DURATION_MS = 45_000;
/** Quiet gap (ms) between bursts before a new active burst counts as another match. */
export const MATCH_QUIET_GAP_MS = 20_000;
/** Cap on single-step active duration accrual (ms) to avoid counting idle gaps. */
export const MATCH_ACTIVE_STEP_CAP_MS = 5_000;
/** Minimum interval (ms) between Analytics Engine ping_sample writes per peer. */
export const PING_SAMPLE_INTERVAL_MS = 30_000;
/** Maximum accepted RTT value (ms) to reject bogus/corrupt client telemetry. */
export const MAX_VALID_RTT_MS = 10_000;

export type RoomCloseReason = "empty" | "idle" | "grace_expired" | "other";

export function sanitizeColo(raw: unknown): string {
  if (typeof raw !== "string") {
    return "UNK";
  }
  const clean = raw.trim().toUpperCase().replace(/[^A-Z0-9-]/g, "");
  return clean.length >= 2 && clean.length <= 8 ? clean : "UNK";
}

export function sanitizeRttMs(raw: unknown): number | null {
  if (typeof raw !== "number" || !Number.isFinite(raw)) {
    return null;
  }
  if (raw < 0 || raw > MAX_VALID_RTT_MS) {
    return null;
  }
  return Math.round(raw);
}

export function createInitialTelemetryState(hostColo?: string): RoomTelemetryState {
  return {
    peak_players: 0,
    total_joins: 0,
    relayed_packets: 0,
    relayed_bytes: 0,
    multi_active_ms: 0,
    matches_played: 0,
    burst_start_ms: null,
    burst_last_active_ms: null,
    burst_counted: false,
    sec_bucket: 0,
    sec_packets: 0,
    host_colo: sanitizeColo(hostColo),
  };
}

export function ensureTelemetryState(cfg: RoomConfig): RoomTelemetryState {
  if (!cfg.stats) {
    cfg.stats = createInitialTelemetryState(cfg.host_colo);
  }
  return cfg.stats;
}

export function recordPeerJoin(
  state: RoomTelemetryState,
  currentPlayers: number,
): void {
  state.total_joins += 1;
  if (currentPlayers > state.peak_players) {
    state.peak_players = currentPlayers;
  }
}

/**
 * Records a relayed UDS binary batch (only called when >= 2 authenticated peers are present).
 * Tracks packet/byte totals and detects distinct active gameplay bursts (matches).
 */
export function recordRelayedBatch(
  state: RoomTelemetryState,
  packetCount: number,
  byteLength: number,
  nowMs: number,
): void {
  if (packetCount <= 0) {
    return;
  }
  state.relayed_packets += packetCount;
  state.relayed_bytes += Math.max(0, byteLength);

  const sec = Math.floor(nowMs / 1000);
  if (state.sec_bucket !== sec) {
    state.sec_bucket = sec;
    state.sec_packets = packetCount;
  } else {
    state.sec_packets += packetCount;
  }

  if (state.sec_packets < MATCH_MIN_PACKETS_PER_SEC) {
    return;
  }

  if (
    state.burst_last_active_ms !== null &&
    nowMs - state.burst_last_active_ms >= MATCH_QUIET_GAP_MS
  ) {
    // Previous burst ended after a quiet lobby/podium interval; start a new burst.
    state.burst_start_ms = nowMs;
    state.burst_last_active_ms = nowMs;
    state.burst_counted = false;
    return;
  }

  if (state.burst_start_ms === null) {
    state.burst_start_ms = nowMs;
    state.burst_last_active_ms = nowMs;
    state.burst_counted = false;
    return;
  }

  if (state.burst_last_active_ms !== null && nowMs > state.burst_last_active_ms) {
    state.multi_active_ms += Math.min(
      nowMs - state.burst_last_active_ms,
      MATCH_ACTIVE_STEP_CAP_MS,
    );
    state.burst_last_active_ms = nowMs;
  }

  if (
    !state.burst_counted &&
    nowMs - state.burst_start_ms >= MATCH_MIN_DURATION_MS
  ) {
    state.matches_played += 1;
    state.burst_counted = true;
  }
}

/** Safely writes a zero-PII data point to Workers Analytics Engine (never throws). */
function safeWrite(
  analytics: AnalyticsEngineDataset | undefined,
  blobs: string[],
  doubles: number[],
  indexes: string[],
): void {
  if (!analytics) {
    return;
  }
  try {
    analytics.writeDataPoint({ blobs, doubles, indexes });
  } catch {
    // Telemetry must never interrupt room lifecycle or packet relay.
  }
}

export function emitClientConnectMetric(
  analytics: AnalyticsEngineDataset | undefined,
  params: {
    region: string;
    unlisted: boolean;
    clientColo: string;
    hostColo: string;
    tcpRttMs: number | null;
    playerCount: number;
  },
): void {
  if (params.tcpRttMs === null) {
    return;
  }
  safeWrite(
    analytics,
    [
      "client_connect",
      params.region,
      params.unlisted ? "unlisted" : "public",
      sanitizeColo(params.clientColo),
      sanitizeColo(params.hostColo),
    ],
    [params.tcpRttMs, params.playerCount],
    [params.region],
  );
}

export function emitPingSampleMetric(
  analytics: AnalyticsEngineDataset | undefined,
  params: {
    region: string;
    unlisted: boolean;
    clientColo: string;
    hostColo: string;
    wsRttMs: number;
    playerCount: number;
  },
): void {
  safeWrite(
    analytics,
    [
      "ping_sample",
      params.region,
      params.unlisted ? "unlisted" : "public",
      sanitizeColo(params.clientColo),
      sanitizeColo(params.hostColo),
    ],
    [params.wsRttMs, params.playerCount],
    [params.region],
  );
}

export function emitRoomClosedMetric(
  analytics: AnalyticsEngineDataset | undefined,
  cfg: RoomConfig,
  reason: RoomCloseReason,
  nowMs: number,
): void {
  const stats = ensureTelemetryState(cfg);
  const durationSec = Math.max(0, Math.round((nowMs - cfg.created_at) / 1000));
  const multiActiveSec = Math.round(stats.multi_active_ms / 1000);
  safeWrite(
    analytics,
    [
      "room_closed",
      cfg.region,
      cfg.unlisted ? "unlisted" : "public",
      sanitizeColo(stats.host_colo || cfg.host_colo),
      reason,
    ],
    [
      durationSec,
      stats.peak_players,
      stats.total_joins,
      stats.matches_played,
      multiActiveSec,
      stats.relayed_packets,
      stats.relayed_bytes,
    ],
    [cfg.region],
  );
}

/** One point per successful StreetPass exchange, so trades can be charted by day. */
export function emitStreetPassExchangeMetric(
  analytics: AnalyticsEngineDataset | undefined,
  params: { gemsTraded: number; uploadedNewGem: boolean; poolSize: number },
): void {
  safeWrite(
    analytics,
    ["streetpass_exchange"],
    [params.gemsTraded, params.uploadedNewGem ? 1 : 0, params.poolSize],
    ["streetpass"],
  );
}
