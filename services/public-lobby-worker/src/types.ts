import type { RegionCode } from "./protocol.js";

export interface AnalyticsEngineDataPoint {
  blobs?: string[];
  doubles?: number[];
  indexes?: string[];
}

export interface AnalyticsEngineDataset {
  writeDataPoint(event?: AnalyticsEngineDataPoint): void;
}

export interface Env {
  DIRECTORY: DurableObjectNamespace;
  ROOM: DurableObjectNamespace;
  STREETPASS: DurableObjectNamespace;
  ANALYTICS?: AnalyticsEngineDataset;
  MAX_ROOMS?: string;
  MAX_PLAYERS_PER_ROOM?: string;
  STREETPASS_GEM_WINDOW_SEC?: string;
}

export type MacAddress = [number, number, number, number, number, number];

export interface RoomSummary {
  id: string;
  name: string;
  description: string;
  region: RegionCode;
  region_label: string;
  host_nickname: string;
  has_password: boolean;
  player_count: number;
  max_players: number;
  protocol_version: number;
  created_at: number;
  updated_at: number;
}

export interface RoomTelemetryState {
  peak_players: number;
  total_joins: number;
  relayed_packets: number;
  relayed_bytes: number;
  multi_active_ms: number;
  matches_played: number;
  burst_start_ms: number | null;
  burst_last_active_ms: number | null;
  burst_counted: boolean;
  sec_bucket: number;
  sec_packets: number;
  host_colo: string;
}

export interface RoomInitPayload {
  id: string;
  name: string;
  description: string;
  region: RegionCode;
  region_label: string;
  max_players: number;
  password_salt: string;
  password_hash: string;
  has_password: boolean;
  host_nickname: string;
  unlisted?: boolean;
  host_token_hash?: string;
  host_colo?: string;
}

export interface RoomConfig extends RoomInitPayload {
  created_at: number;
  active: boolean;
  had_player: boolean;
  host_mac?: MacAddress | null;
  ban_salt?: string;
  banned_ip_hashes?: string[];
  stats?: RoomTelemetryState;
}

export interface ClientAttachment {
  authenticated: boolean;
  mac: MacAddress | null;
  nick: string;
  game: string;
  connectedAt: number;
  ipHash?: string;
  colo?: string;
  tcpRttMs?: number | null;
  lastPingMetricAt?: number;
  lastGemRelayAt?: number;
}

export interface MemberEntry {
  nick: string;
  mac: MacAddress;
  game: string;
}
