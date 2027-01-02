import {
  base64DecodeStrict,
  base64Encode,
  sha256Bytes,
  validateAndCanonicalizeGem,
} from "./streetpass_validate.js";
import { emitStreetPassExchangeMetric } from "./telemetry.js";
import type { Env } from "./types.js";

const MAX_POOL_ROWS = 5_000;
const MAX_RATE_ROWS = 10_000;
const MAX_IP_EXCHANGES_PER_WINDOW = 10;
const GEM_TTL_MS = 30 * 24 * 3600 * 1000;
const SALT_ROTATION_MS = 24 * 3600 * 1000;
const PRUNE_ALARM_INTERVAL_MS = 6 * 3600 * 1000;
/** Two gems per install in any 15 minutes, one per exchange (a chapter clear or Together match). */
const DEFAULT_GEM_WINDOW_SEC = 900;
const MAX_EXCLUDE_HASHES = 64;
const MAX_WANT = 1;
const MAX_OUTBOX_B64_CHARS = 6_000;
const HEX_64_REGEX = /^[0-9a-f]{64}$/;
/** Gems seeded by hand to test the live pool. Handing one out is not a trade between players. */
const SEEDED_GEM_HASHES: ReadonlySet<string> = new Set([
  "feccdb5e2a782165623687eedd6ed8deb79409f7de08ea6f402feab22d01451d", // Palutena
  "ac8c18fcd20158140126683d2bb04db46a72a19c4b0b0ed423b576f8d9674f25", // Viridi
]);

/** All-time totals kept in `meta`. Plain counts, never tied to a player. */
type TotalKey = "total_exchanges" | "total_gems_uploaded" | "total_gems_traded";

interface GemKeyRow extends Record<string, SqlStorageValue> {
  sender_token: string;
  gem_hash: string;
}

interface GemRow extends Record<string, SqlStorageValue> {
  sender_token: string;
  gem_hash: string;
  cec_blob: ArrayBuffer;
  weapon_id: number;
  weapon_value: number;
  sender_name: string;
  updated_at: number;
}

interface RateRow extends Record<string, SqlStorageValue> {
  prev_gem_at: number;
  last_gem_at: number;
}

interface IpRateRow extends Record<string, SqlStorageValue> {
  window_start: number;
  count: number;
}

function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i]!.toString(16).padStart(2, "0");
  }
  return out;
}

function generateSaltHex(): string {
  const buf = new Uint8Array(32);
  crypto.getRandomValues(buf);
  return bytesToHex(buf);
}

function jsonResp(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8" },
  });
}

export class StreetPassDO implements DurableObject {
  private readonly ctx: DurableObjectState;
  private readonly env: Env;

  constructor(ctx: DurableObjectState, env: Env) {
    this.ctx = ctx;
    this.env = env;
    this.ctx.storage.sql.exec(`
      CREATE TABLE IF NOT EXISTS gem_pool (
        sender_token TEXT PRIMARY KEY,
        gem_hash TEXT NOT NULL,
        cec_blob BLOB NOT NULL,
        weapon_id INTEGER NOT NULL,
        weapon_value INTEGER NOT NULL,
        sender_name TEXT NOT NULL,
        updated_at INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_gem_pool_updated ON gem_pool(updated_at);
      CREATE INDEX IF NOT EXISTS idx_gem_pool_hash ON gem_pool(gem_hash);
      CREATE TABLE IF NOT EXISTS sender_rate (
        sender_token TEXT PRIMARY KEY,
        last_exchange_at INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_sender_rate_at ON sender_rate(last_exchange_at);
      CREATE TABLE IF NOT EXISTS ip_rate (
        ip_hash TEXT PRIMARY KEY,
        window_start INTEGER NOT NULL,
        count INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_ip_rate_start ON ip_rate(window_start);
      CREATE TABLE IF NOT EXISTS meta (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
      );
    `);
    // Pools created before the two-gem limit lack its columns.
    const columns = this.ctx.storage.sql
      .exec<{ name: string }>("PRAGMA table_info(sender_rate)")
      .toArray();
    if (!columns.some((c) => c.name === "last_gem_at")) {
      this.ctx.storage.sql.exec(`
        ALTER TABLE sender_rate ADD COLUMN prev_gem_at INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE sender_rate ADD COLUMN last_gem_at INTEGER NOT NULL DEFAULT 0;
      `);
    }
  }

  private getOrRotateIpSalt(now: number): string {
    const saltRow = this.ctx.storage.sql
      .exec<{ value: string }>("SELECT value FROM meta WHERE key = 'ip_salt'")
      .toArray();
    const atRow = this.ctx.storage.sql
      .exec<{ value: string }>("SELECT value FROM meta WHERE key = 'ip_salt_at'")
      .toArray();
    const saltAt = atRow.length > 0 ? Number(atRow[0]!.value) : 0;
    if (saltRow.length > 0 && now - saltAt < SALT_ROTATION_MS) {
      return saltRow[0]!.value;
    }
    const fresh = generateSaltHex();
    this.ctx.storage.sql.exec(
      "INSERT INTO meta (key, value) VALUES ('ip_salt', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
      fresh,
    );
    this.ctx.storage.sql.exec(
      "INSERT INTO meta (key, value) VALUES ('ip_salt_at', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
      String(now),
    );
    this.ctx.storage.sql.exec("DELETE FROM ip_rate");
    return fresh;
  }

  private async hashInternalClientKey(clientKey: string, now: number): Promise<string> {
    const salt = this.getOrRotateIpSalt(now);
    const bytes = new TextEncoder().encode(`${salt}:${clientKey}`);
    return bytesToHex(await sha256Bytes(bytes));
  }

  /** Length of the window in which one install may receive at most two gems. */
  private getGemWindowMs(): number {
    const parsed = Number(this.env.STREETPASS_GEM_WINDOW_SEC ?? DEFAULT_GEM_WINDOW_SEC);
    const valid = Number.isFinite(parsed) && parsed >= 1 && parsed <= 86_400;
    return (valid ? parsed : DEFAULT_GEM_WINDOW_SEC) * 1000;
  }

  /** When an install's last two gems were handed out; 0 for none. */
  private readGemTimes(senderToken: string): { previous: number; last: number } {
    const row = this.ctx.storage.sql
      .exec<RateRow>(
        "SELECT prev_gem_at, last_gem_at FROM sender_rate WHERE sender_token = ?",
        senderToken,
      )
      .toArray()[0];
    return { previous: Number(row?.prev_gem_at ?? 0), last: Number(row?.last_gem_at ?? 0) };
  }

  private pruneExpired(now: number): void {
    const cutoff = now - GEM_TTL_MS;
    this.ctx.storage.sql.exec(
      "DELETE FROM gem_pool WHERE updated_at < ?",
      cutoff,
    );
    this.ctx.storage.sql.exec(
      "DELETE FROM sender_rate WHERE last_exchange_at < ?",
      cutoff,
    );
    this.ctx.storage.sql.exec(
      "DELETE FROM ip_rate WHERE window_start < ?",
      now - 24 * 3600 * 1000,
    );
  }

  private readTotal(key: TotalKey): number {
    const rows = this.ctx.storage.sql
      .exec<{ value: string }>("SELECT value FROM meta WHERE key = ?", key)
      .toArray();
    return rows.length > 0 ? Number(rows[0]!.value) : 0;
  }

  private addToTotal(key: TotalKey, amount: number): void {
    if (amount <= 0) {
      return;
    }
    this.ctx.storage.sql.exec(
      "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
      key,
      String(this.readTotal(key) + amount),
    );
  }

  private countPool(): number {
    const row = this.ctx.storage.sql
      .exec<{ cnt: number }>("SELECT COUNT(*) AS cnt FROM gem_pool")
      .one();
    return Number(row.cnt ?? 0);
  }

  private countTable(table: "sender_rate" | "ip_rate"): number {
    const row = this.ctx.storage.sql
      .exec<{ cnt: number }>(`SELECT COUNT(*) AS cnt FROM ${table}`)
      .one();
    return Number(row.cnt ?? 0);
  }

  private hasAnyRows(): boolean {
    return (
      this.countPool() > 0 ||
      this.countTable("sender_rate") > 0 ||
      this.countTable("ip_rate") > 0
    );
  }

  private async ensureAlarm(now: number): Promise<void> {
    if (this.hasAnyRows()) {
      if ((await this.ctx.storage.getAlarm()) === null) {
        await this.ctx.storage.setAlarm(now + PRUNE_ALARM_INTERVAL_MS);
      }
    }
  }

  async alarm(): Promise<void> {
    const now = Date.now();
    this.pruneExpired(now);
    if (this.hasAnyRows()) {
      await this.ctx.storage.setAlarm(now + PRUNE_ALARM_INTERVAL_MS);
    }
  }

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const now = Date.now();

    if (request.method === "GET" && url.pathname === "/stats") {
      // Strictly read-only: pruning runs on the 6h alarm and on POST /exchange.
      return jsonResp({
        ok: true,
        pool_size: this.countPool(),
        gems_traded: this.readTotal("total_gems_traded"),
        gems_uploaded: this.readTotal("total_gems_uploaded"),
        exchanges: this.readTotal("total_exchanges"),
        // One row per install seen in the last 30 days (GEM_TTL_MS).
        active_installs_30d: this.countTable("sender_rate"),
      });
    }

    const withdraw = url.pathname === "/withdraw";
    if (request.method !== "POST" || !(withdraw || url.pathname === "/exchange")) {
      return jsonResp({ error: "Not found" }, 404);
    }

    let body: Record<string, unknown>;
    try {
      const parsed = (await request.json()) as unknown;
      if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
        return jsonResp({ error: "Invalid JSON body." }, 400);
      }
      body = parsed as Record<string, unknown>;
    } catch {
      return jsonResp({ error: "Invalid JSON body." }, 400);
    }

    if (body.v !== 1) {
      return jsonResp({ error: "Unsupported StreetPass protocol version." }, 400);
    }

    const senderToken = body.sender_token;
    if (typeof senderToken !== "string" || !HEX_64_REGEX.test(senderToken)) {
      return jsonResp({ error: "Invalid sender_token." }, 400);
    }

    // The player turned the relay off. The token is known only to the install that sent the gem.
    // Its rate row stays, so this can't be used to reset the gem limit.
    if (withdraw) {
      this.ctx.storage.sql.exec("DELETE FROM gem_pool WHERE sender_token = ?", senderToken);
      return jsonResp({ ok: true });
    }

    const hasOutbox = body.outbox_b64 !== undefined && body.outbox_b64 !== null && body.outbox_b64 !== "";
    if (hasOutbox) {
      if (
        typeof body.outbox_b64 !== "string" ||
        body.outbox_b64.length > MAX_OUTBOX_B64_CHARS
      ) {
        return jsonResp({ error: "Invalid outbox_b64." }, 400);
      }
    }

    const rawWant = body.want ?? 1;
    const minWant = hasOutbox ? 0 : 1;
    if (
      typeof rawWant !== "number" ||
      !Number.isInteger(rawWant) ||
      rawWant < minWant ||
      rawWant > MAX_WANT
    ) {
      return jsonResp(
        { error: hasOutbox ? "Invalid want count (0..1)." : "Invalid want count (1)." },
        400,
      );
    }
    const want = rawWant;

    const excludeSet = new Set<string>();
    if (body.exclude_hashes !== undefined) {
      if (
        !Array.isArray(body.exclude_hashes) ||
        body.exclude_hashes.length > MAX_EXCLUDE_HASHES
      ) {
        return jsonResp({ error: "Invalid exclude_hashes." }, 400);
      }
      for (const h of body.exclude_hashes) {
        if (typeof h !== "string" || !HEX_64_REGEX.test(h)) {
          return jsonResp({ error: "Invalid hash in exclude_hashes." }, 400);
        }
        excludeSet.add(h);
      }
    }

    const windowMs = this.getGemWindowMs();

    // Durable per-IP(/64) Sybil quota inside SQLite (raw IPs never stored).
    const internalClientKey = request.headers.get("X-Internal-Client-Key");
    let ipHash: string | null = null;
    if (internalClientKey && HEX_64_REGEX.test(internalClientKey)) {
      ipHash = await this.hashInternalClientKey(internalClientKey, now);
      const ipRows = this.ctx.storage.sql
        .exec<IpRateRow>(
          "SELECT window_start, count FROM ip_rate WHERE ip_hash = ?",
          ipHash,
        )
        .toArray();
      if (ipRows.length > 0) {
        const ws = Number(ipRows[0]!.window_start);
        const cnt = Number(ipRows[0]!.count);
        if (now - ws < windowMs && cnt >= MAX_IP_EXCHANGES_PER_WINDOW) {
          const retryAfter = Math.max(1, Math.ceil((windowMs - (now - ws)) / 1000));
          return jsonResp(
            {
              error: "Too many StreetPass exchanges from this network.",
              next_allowed_sec: retryAfter,
            },
            429,
          );
        }
      }
    }

    this.pruneExpired(now);

    let ownGemHash: string | null = null;
    let uploadedNewGem = false;
    if (hasOutbox) {
      const decoded = base64DecodeStrict(body.outbox_b64 as string);
      if (decoded === null) {
        return jsonResp(
          { error: "Invalid base64 encoding.", reject_reason: "BadBase64" },
          400,
        );
      }
      const checked = await validateAndCanonicalizeGem(decoded);
      if (!checked.ok) {
        return jsonResp(
          {
            error: "Rejected invalid Weapon Gem.",
            reject_reason: checked.reason,
          },
          400,
        );
      }
      ownGemHash = checked.gem.gemHash;
      excludeSet.add(ownGemHash);

      // Deduplicate by gem_hash across sender_tokens so rotating tokens cannot
      // clone one gem to fill/evict the global pool. If a different token uploads
      // the exact same gem, transfer ownership to the new token (removing any
      // previous row held by it) so the new install can replace or withdraw it
      // without creating duplicate pool rows.
      const dupHash = this.ctx.storage.sql
        .exec<{ sender_token: string }>(
          "SELECT sender_token FROM gem_pool WHERE gem_hash = ? LIMIT 1",
          checked.gem.gemHash,
        )
        .toArray();
      if (dupHash.length > 0) {
        const oldToken = dupHash[0]!.sender_token;
        if (oldToken === senderToken) {
          this.ctx.storage.sql.exec(
            "UPDATE gem_pool SET updated_at = ? WHERE sender_token = ?",
            now,
            oldToken,
          );
        } else {
          this.ctx.storage.sql.exec(
            "DELETE FROM gem_pool WHERE sender_token = ?",
            senderToken,
          );
          this.ctx.storage.sql.exec(
            "UPDATE gem_pool SET sender_token = ?, updated_at = ? WHERE sender_token = ?",
            senderToken,
            now,
            oldToken,
          );
        }
      } else {
        const exists = this.ctx.storage.sql
          .exec<{ cnt: number }>(
            "SELECT COUNT(*) AS cnt FROM gem_pool WHERE sender_token = ?",
            senderToken,
          )
          .one();
        if (Number(exists.cnt ?? 0) === 0 && this.countPool() >= MAX_POOL_ROWS) {
          this.ctx.storage.sql.exec(
            "DELETE FROM gem_pool WHERE sender_token IN (SELECT sender_token FROM gem_pool ORDER BY updated_at ASC LIMIT 1)",
          );
        }
        this.ctx.storage.sql.exec(
          `INSERT INTO gem_pool (sender_token, gem_hash, cec_blob, weapon_id, weapon_value, sender_name, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?)
           ON CONFLICT(sender_token) DO UPDATE SET
             gem_hash = excluded.gem_hash,
             cec_blob = excluded.cec_blob,
             weapon_id = excluded.weapon_id,
             weapon_value = excluded.weapon_value,
             sender_name = excluded.sender_name,
             updated_at = excluded.updated_at`,
          senderToken,
          checked.gem.gemHash,
          checked.gem.canonicalCec,
          checked.gem.weaponId,
          checked.gem.weaponValue,
          checked.gem.senderName,
          now,
        );
        uploadedNewGem = true;
      }
    }

    // Two-phase random sample: scan only lightweight key columns first, then
    // fetch 608B cec_blob only for the <= want winning rows.
    const picked: Array<{
      gem_hash: string;
      weapon_id: number;
      weapon_value: number;
      sender_name: string;
      cec_b64: string;
    }> = [];
    // Read after the last `await`, so parallel requests can't each see an unused allowance.
    // Over the limit, the upload above still counts; there is just no gem back.
    let gemTimes = this.readGemTimes(senderToken);
    if (want > 0 && now - gemTimes.previous >= windowMs) {
      const candidateKeys = this.ctx.storage.sql
        .exec<GemKeyRow>(
          "SELECT sender_token, gem_hash FROM gem_pool WHERE sender_token != ? ORDER BY RANDOM() LIMIT 64",
          senderToken,
        )
        .toArray();
      const chosenTokens: string[] = [];
      const seenHashes = new Set<string>(excludeSet);
      for (const row of candidateKeys) {
        if (chosenTokens.length >= want) break;
        if (seenHashes.has(row.gem_hash)) continue;
        seenHashes.add(row.gem_hash);
        chosenTokens.push(row.sender_token);
      }
      for (const tok of chosenTokens) {
        const rows = this.ctx.storage.sql
          .exec<GemRow>(
            "SELECT sender_token, gem_hash, cec_blob, weapon_id, weapon_value, sender_name, updated_at FROM gem_pool WHERE sender_token = ? LIMIT 1",
            tok,
          )
          .toArray();
        if (rows.length === 0) continue;
        const row = rows[0]!;
        picked.push({
          gem_hash: row.gem_hash,
          weapon_id: Number(row.weapon_id),
          weapon_value: Number(row.weapon_value),
          sender_name: row.sender_name,
          cec_b64: base64Encode(new Uint8Array(row.cec_blob)),
        });
      }
    }

    if (picked.length > 0) {
      gemTimes = { previous: gemTimes.last, last: now };
    }

    // Enforce bounded sender_rate and ip_rate table sizes.
    const rateExists = this.ctx.storage.sql
      .exec<{ cnt: number }>(
        "SELECT COUNT(*) AS cnt FROM sender_rate WHERE sender_token = ?",
        senderToken,
      )
      .one();
    if (Number(rateExists.cnt ?? 0) === 0 && this.countTable("sender_rate") >= MAX_RATE_ROWS) {
      this.ctx.storage.sql.exec(
        "DELETE FROM sender_rate WHERE sender_token IN (SELECT sender_token FROM sender_rate ORDER BY last_exchange_at ASC LIMIT 1)",
      );
    }
    this.ctx.storage.sql.exec(
      `INSERT INTO sender_rate (sender_token, last_exchange_at, prev_gem_at, last_gem_at)
       VALUES (?, ?, ?, ?)
       ON CONFLICT(sender_token) DO UPDATE SET
         last_exchange_at = excluded.last_exchange_at,
         prev_gem_at = excluded.prev_gem_at,
         last_gem_at = excluded.last_gem_at`,
      senderToken,
      now,
      gemTimes.previous,
      gemTimes.last,
    );

    if (ipHash !== null) {
      const ipRows = this.ctx.storage.sql
        .exec<IpRateRow>(
          "SELECT window_start, count FROM ip_rate WHERE ip_hash = ?",
          ipHash,
        )
        .toArray();
      if (ipRows.length > 0 && now - Number(ipRows[0]!.window_start) < windowMs) {
        this.ctx.storage.sql.exec(
          "UPDATE ip_rate SET count = count + 1 WHERE ip_hash = ?",
          ipHash,
        );
      } else {
        if (ipRows.length === 0 && this.countTable("ip_rate") >= MAX_RATE_ROWS) {
          this.ctx.storage.sql.exec(
            "DELETE FROM ip_rate WHERE ip_hash IN (SELECT ip_hash FROM ip_rate ORDER BY window_start ASC LIMIT 1)",
          );
        }
        this.ctx.storage.sql.exec(
          `INSERT INTO ip_rate (ip_hash, window_start, count)
           VALUES (?, ?, 1)
           ON CONFLICT(ip_hash) DO UPDATE SET window_start = excluded.window_start, count = 1`,
          ipHash,
          now,
        );
      }
    }

    const tradedNow = picked.filter((g) => !SEEDED_GEM_HASHES.has(g.gem_hash)).length;
    this.addToTotal("total_exchanges", 1);
    this.addToTotal("total_gems_uploaded", uploadedNewGem ? 1 : 0);
    this.addToTotal("total_gems_traded", tradedNow);

    await this.ensureAlarm(now);

    const poolSize = this.countPool();
    emitStreetPassExchangeMetric(this.env.ANALYTICS, {
      gemsTraded: tradedNow,
      uploadedNewGem,
      poolSize,
    });

    return jsonResp({
      gems: picked,
      // False if the sender's gem was already in the pool.
      gem_added: uploadedNewGem,
      pool_size: poolSize,
      gems_traded: this.readTotal("total_gems_traded"),
      next_allowed_sec: Math.max(0, Math.ceil((gemTimes.previous + windowMs - now) / 1000)),
    });
  }
}
