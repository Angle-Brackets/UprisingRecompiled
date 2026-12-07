import type { RegionCode } from "./protocol.js";

export interface Env {
  DIRECTORY: DurableObjectNamespace;
  ROOM: DurableObjectNamespace;
  MAX_ROOMS?: string;
  MAX_PLAYERS_PER_ROOM?: string;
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
}

export interface RoomConfig extends RoomInitPayload {
  created_at: number;
  active: boolean;
  had_player: boolean;
  host_mac?: MacAddress | null;
  ban_salt?: string;
  banned_ip_hashes?: string[];
}

export interface ClientAttachment {
  authenticated: boolean;
  mac: MacAddress | null;
  nick: string;
  game: string;
  connectedAt: number;
  ipHash?: string;
}

export interface MemberEntry {
  nick: string;
  mac: MacAddress;
  game: string;
}
