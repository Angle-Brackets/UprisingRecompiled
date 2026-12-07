import { DurableObject } from "cloudflare:workers";
import type { RegionCode } from "./protocol.js";
import type { Env, RoomSummary } from "./types.js";

const STALE_ROOM_TTL_MS = 120_000;
const PRUNE_ALARM_INTERVAL_MS = 60_000;

type RoomRow = {
  id: string;
  name: string;
  description: string;
  region: string;
  region_label: string;
  host_nickname: string;
  has_password: number;
  player_count: number;
  max_players: number;
  protocol_version: number;
  created_at: number;
  updated_at: number;
};

export class DirectoryDO extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.ctx.storage.sql.exec(`
      CREATE TABLE IF NOT EXISTS rooms (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        description TEXT NOT NULL,
        region TEXT NOT NULL,
        region_label TEXT NOT NULL,
        host_nickname TEXT NOT NULL,
        has_password INTEGER NOT NULL,
        player_count INTEGER NOT NULL,
        max_players INTEGER NOT NULL,
        protocol_version INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      )
    `);
  }

  private getMaxRooms(): number {
    const parsed = Number(this.env.MAX_ROOMS ?? "200");
    return Number.isFinite(parsed) && parsed > 0 ? Math.trunc(parsed) : 200;
  }

  private pruneStale(now: number): void {
    const cutoff = now - STALE_ROOM_TTL_MS;
    this.ctx.storage.sql.exec("DELETE FROM rooms WHERE updated_at < ?", cutoff);
  }

  private getRoomCount(): number {
    const row = this.ctx.storage.sql
      .exec<{ cnt: number }>("SELECT COUNT(*) AS cnt FROM rooms WHERE player_count > 0")
      .one();
    return Number(row.cnt ?? 0);
  }

  private async ensurePruneAlarm(now: number): Promise<void> {
    const count = this.getRoomCount();
    if (count > 0) {
      const existing = await this.ctx.storage.getAlarm();
      if (existing === null) {
        await this.ctx.storage.setAlarm(now + PRUNE_ALARM_INTERVAL_MS);
      }
    }
  }

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const now = Date.now();

    if (request.method === "GET" && url.pathname === "/rooms") {
      this.pruneStale(now);
      const cursor = this.ctx.storage.sql.exec<RoomRow>(`
        SELECT
          id,
          name,
          description,
          region,
          region_label,
          host_nickname,
          has_password,
          player_count,
          max_players,
          protocol_version,
          created_at,
          updated_at
        FROM rooms
        WHERE player_count > 0
        ORDER BY player_count DESC, created_at DESC
      `);

      const rooms: RoomSummary[] = [];
      for (const row of cursor) {
        rooms.push({
          id: row.id,
          name: row.name,
          description: row.description,
          region: row.region as RegionCode,
          region_label: row.region_label,
          host_nickname: row.host_nickname,
          has_password: Boolean(row.has_password),
          player_count: Number(row.player_count),
          max_players: Number(row.max_players),
          protocol_version: Number(row.protocol_version),
          created_at: Number(row.created_at),
          updated_at: Number(row.updated_at),
        });
      }

      return Response.json({ rooms });
    }

    if (request.method === "GET" && url.pathname === "/capacity") {
      this.pruneStale(now);
      if (this.getRoomCount() >= this.getMaxRooms()) {
        return Response.json(
          { error: "Public lobby room limit reached." },
          { status: 503 },
        );
      }
      return Response.json({ ok: true });
    }

    if (request.method === "POST" && url.pathname === "/upsert") {
      let body: Partial<RoomSummary>;
      try {
        body = (await request.json()) as Partial<RoomSummary>;
      } catch {
        return Response.json({ error: "Invalid JSON" }, { status: 400 });
      }

      if (typeof body.id !== "string" || body.id.length === 0) {
        return Response.json({ error: "Missing room id" }, { status: 400 });
      }

      this.pruneStale(now);

      const existing = this.ctx.storage.sql
        .exec<{ id: string }>("SELECT id FROM rooms WHERE id = ?", body.id)
        .toArray();

      if (existing.length === 0) {
        const count = this.getRoomCount();
        if (count >= this.getMaxRooms()) {
          return Response.json(
            { error: "Public lobby room limit reached." },
            { status: 503 },
          );
        }
      }

      const createdAt =
        typeof body.created_at === "number" && Number.isFinite(body.created_at)
          ? Math.trunc(body.created_at)
          : now;
      const updatedAt =
        typeof body.updated_at === "number" && Number.isFinite(body.updated_at)
          ? Math.trunc(body.updated_at)
          : now;

      this.ctx.storage.sql.exec(
        `
        INSERT INTO rooms (
          id,
          name,
          description,
          region,
          region_label,
          host_nickname,
          has_password,
          player_count,
          max_players,
          protocol_version,
          created_at,
          updated_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(id) DO UPDATE SET
          name = excluded.name,
          description = excluded.description,
          region = excluded.region,
          region_label = excluded.region_label,
          host_nickname = excluded.host_nickname,
          has_password = excluded.has_password,
          player_count = excluded.player_count,
          max_players = excluded.max_players,
          protocol_version = excluded.protocol_version,
          updated_at = excluded.updated_at
        `,
        body.id,
        String(body.name ?? "Kid Icarus Room"),
        String(body.description ?? ""),
        String(body.region ?? "enam"),
        String(body.region_label ?? "NA-East"),
        String(body.host_nickname ?? ""),
        body.has_password ? 1 : 0,
        Math.max(0, Math.trunc(Number(body.player_count ?? 0))),
        Math.max(2, Math.trunc(Number(body.max_players ?? 6))),
        Math.trunc(Number(body.protocol_version ?? 2)),
        createdAt,
        updatedAt,
      );

      await this.ensurePruneAlarm(now);
      return Response.json({ ok: true });
    }

    if (request.method === "POST" && url.pathname === "/remove") {
      let body: { id?: unknown };
      try {
        body = (await request.json()) as { id?: unknown };
      } catch {
        return Response.json({ error: "Invalid JSON" }, { status: 400 });
      }

      if (typeof body.id === "string" && body.id.length > 0) {
        this.ctx.storage.sql.exec("DELETE FROM rooms WHERE id = ?", body.id);
      }

      return Response.json({ ok: true });
    }

    return Response.json({ error: "Not found" }, { status: 404 });
  }

  async alarm(): Promise<void> {
    const now = Date.now();
    this.pruneStale(now);
    const remaining = this.getRoomCount();
    if (remaining > 0) {
      await this.ctx.storage.setAlarm(now + PRUNE_ALARM_INTERVAL_MS);
    }
  }
}
