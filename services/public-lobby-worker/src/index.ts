import {
  PROTOCOL_VERSION,
  generateRoomId,
  generateSalt,
  hashPassword,
  isRegionCode,
  isValidRoomId,
  resolveRegion,
  sanitizeDescription,
  sanitizeMaxPlayers,
  sanitizeNickname,
  sanitizePassword,
  sanitizeRoomName,
  sha256Hex,
} from "./protocol.js";
import type { CfGeoHint } from "./protocol.js";
import { sanitizeColo, sanitizeRttMs } from "./telemetry.js";
import type { Env, RoomInitPayload } from "./types.js";

export { DirectoryDO } from "./directory.js";
export { RoomDO } from "./room.js";
export { StreetPassDO } from "./streetpass.js";

const CORS_HEADERS: Readonly<Record<string, string>> = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
  "Access-Control-Allow-Headers": "Content-Type",
};

const RATE_LIMIT_WINDOW_MS = 60_000;
const RATE_LIMIT_MAX_CREATES = 10;
const RATE_LIMIT_MAX_WS_UPGRADES = 60;
const RATE_LIMIT_MAX_STREETPASS = 12;
const RATE_LIMIT_SALT_ROTATION_MS = 10 * 60_000;
const RATE_LIMIT_MAX_BUCKETS = 5_000;
const RATE_LIMIT_MAX_STREETPASS_STATS = 30;
const MAX_CREATE_BODY_BYTES = 8_192;
const MAX_STREETPASS_BODY_BYTES = 12_288;

function expandIpv6Hextets(ip: string): string[] | null {
  const clean = ip.split("%")[0]!.trim();
  if (!clean.includes(":")) return null;
  const halves = clean.split("::");
  if (halves.length > 2) return null;
  const left = halves[0] ? halves[0].split(":").filter(Boolean) : [];
  const right = halves.length === 2 && halves[1] ? halves[1].split(":").filter(Boolean) : [];
  if (halves.length === 1 && left.length !== 8) return null;
  const missing = 8 - (left.length + right.length);
  if (missing < 0) return null;
  const full = [...left, ...Array(missing).fill("0"), ...right];
  if (full.length !== 8) return null;
  return full.map((h) => h.padStart(4, "0").toLowerCase());
}

/** Normalizes IPv6 addresses to their `/64` prefix so rotating interface IDs share one bucket. */
function normalizeClientIp(rawIp: string): string {
  const trimmed = rawIp.trim();
  if (!trimmed) return "local";
  const hextets = expandIpv6Hextets(trimmed);
  if (hextets) {
    return `${hextets[0]}:${hextets[1]}:${hextets[2]}:${hextets[3]}::/64`;
  }
  return trimmed;
}

let rateLimitSalt = "";
let rateLimitSaltCreatedAt = 0;
const rateLimitBuckets = new Map<string, number[]>();
const wsUpgradeBuckets = new Map<string, number[]>();
const streetPassBuckets = new Map<string, number[]>();

function ensureRateLimitSalt(now: number): string {
  if (
    !rateLimitSalt ||
    now - rateLimitSaltCreatedAt >= RATE_LIMIT_SALT_ROTATION_MS
  ) {
    rateLimitSalt = generateSalt();
    rateLimitSaltCreatedAt = now;
    rateLimitBuckets.clear();
    wsUpgradeBuckets.clear();
    streetPassBuckets.clear();
  }
  return rateLimitSalt;
}

function pruneBuckets(buckets: Map<string, number[]>, cutoff: number): void {
  for (const [bucketKey, timestamps] of buckets.entries()) {
    const recent = timestamps.filter((ts) => ts > cutoff);
    if (recent.length === 0) {
      buckets.delete(bucketKey);
    } else if (recent.length !== timestamps.length) {
      buckets.set(bucketKey, recent);
    }
  }
  if (buckets.size >= RATE_LIMIT_MAX_BUCKETS) {
    for (const oldestKey of buckets.keys()) {
      buckets.delete(oldestKey);
      if (buckets.size < RATE_LIMIT_MAX_BUCKETS) {
        break;
      }
    }
  }
}

async function checkIpRateLimit(
  request: Request,
  buckets: Map<string, number[]>,
  maxRequests: number,
  now: number,
): Promise<boolean> {
  const salt = ensureRateLimitSalt(now);
  const rawIp = normalizeClientIp(request.headers.get("CF-Connecting-IP") ?? "local");
  const key = await sha256Hex(`${salt}:${rawIp}`);

  const cutoff = now - RATE_LIMIT_WINDOW_MS;
  const existing = buckets.get(key) ?? [];
  const recent = existing.filter((ts) => ts > cutoff);

  if (recent.length >= maxRequests) {
    buckets.delete(key);
    buckets.set(key, recent);
    return false;
  }

  recent.push(now);
  if (!buckets.has(key) && buckets.size >= RATE_LIMIT_MAX_BUCKETS) {
    pruneBuckets(buckets, cutoff);
  }
  buckets.delete(key);
  buckets.set(key, recent);
  return true;
}

async function readBoundedTextBody(
  request: Request,
  maxBytes: number,
): Promise<{ ok: true; text: string } | { ok: false; status: 413 }> {
  const contentLengthHeader = request.headers.get("Content-Length");
  if (contentLengthHeader !== null) {
    const declared = Number(contentLengthHeader.trim());
    if (Number.isFinite(declared) && declared > maxBytes) {
      await request.body?.cancel();
      return { ok: false, status: 413 };
    }
  }

  if (!request.body) {
    return { ok: true, text: "" };
  }

  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let totalBytes = 0;

  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      if (!value || value.byteLength === 0) {
        continue;
      }
      totalBytes += value.byteLength;
      if (totalBytes > maxBytes) {
        await reader.cancel();
        return { ok: false, status: 413 };
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }

  if (totalBytes === 0) {
    return { ok: true, text: "" };
  }

  const combined = new Uint8Array(totalBytes);
  let offset = 0;
  for (const chunk of chunks) {
    combined.set(chunk, offset);
    offset += chunk.byteLength;
  }

  return { ok: true, text: new TextDecoder().decode(combined) };
}

function jsonResponse(
  body: unknown,
  status = 200,
  extraHeaders?: Record<string, string>,
): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      ...CORS_HEADERS,
      ...extraHeaders,
    },
  });
}

function withCors(response: Response): Response {
  const headers = new Headers(response.headers);
  for (const [k, v] of Object.entries(CORS_HEADERS)) {
    headers.set(k, v);
  }
  return new Response(response.body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

const ROOM_WS_PATH_REGEX = /^\/v1\/rooms\/([^/]+)\/ws$/;

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204, headers: CORS_HEADERS });
    }

    const url = new URL(request.url);
    const { pathname } = url;

    if (request.method === "GET" && pathname === "/v1/health") {
      return jsonResponse({
        ok: true,
        protocol_version: PROTOCOL_VERSION,
      });
    }

    if (request.method === "GET" && pathname === "/v1/streetpass/stats") {
      const allowed = await checkIpRateLimit(
        request,
        streetPassBuckets,
        RATE_LIMIT_MAX_STREETPASS_STATS,
        Date.now(),
      );
      if (!allowed) {
        return jsonResponse(
          { error: "Too many StreetPass requests. Please wait a moment." },
          429,
          { "Retry-After": "60" },
        );
      }
      const spStub = env.STREETPASS.get(env.STREETPASS.idFromName("global"));
      const res = await spStub.fetch("https://streetpass.internal/stats", {
        method: "GET",
      });
      return withCors(res);
    }

    const streetPassAction = pathname.match(/^\/v1\/streetpass\/(exchange|withdraw)$/)?.[1];
    if (request.method === "POST" && streetPassAction) {
      const allowed = await checkIpRateLimit(
        request,
        streetPassBuckets,
        RATE_LIMIT_MAX_STREETPASS,
        Date.now(),
      );
      if (!allowed) {
        return jsonResponse(
          { error: "Too many StreetPass exchanges. Please wait a moment." },
          429,
          { "Retry-After": "60" },
        );
      }
      const bodyResult = await readBoundedTextBody(
        request,
        MAX_STREETPASS_BODY_BYTES,
      );
      if (!bodyResult.ok) {
        return jsonResponse({ error: "Request body too large." }, 413);
      }
      const salt = ensureRateLimitSalt(Date.now());
      const normIp = normalizeClientIp(request.headers.get("CF-Connecting-IP") ?? "local");
      const internalClientKey = await sha256Hex(`sp:${salt}:${normIp}`);
      const spStub = env.STREETPASS.get(env.STREETPASS.idFromName("global"));
      const headers = new Headers();
      headers.set("Content-Type", "application/json");
      headers.set("X-Internal-Client-Key", internalClientKey);
      const res = await spStub.fetch(`https://streetpass.internal/${streetPassAction}`, {
        method: "POST",
        headers,
        body: bodyResult.text,
      });
      return withCors(res);
    }

    if (request.method === "GET" && pathname === "/v1/rooms") {
      const dirStub = env.DIRECTORY.get(env.DIRECTORY.idFromName("global"));
      const res = await dirStub.fetch("https://directory.internal/rooms", {
        method: "GET",
      });
      return withCors(res);
    }

    if (request.method === "POST" && pathname === "/v1/rooms") {
      const allowed = await checkIpRateLimit(
        request,
        rateLimitBuckets,
        RATE_LIMIT_MAX_CREATES,
        Date.now(),
      );
      if (!allowed) {
        return jsonResponse(
          { error: "Too many rooms created. Please try again shortly." },
          429,
          { "Retry-After": "60" },
        );
      }

      const bodyResult = await readBoundedTextBody(
        request,
        MAX_CREATE_BODY_BYTES,
      );
      if (!bodyResult.ok) {
        return jsonResponse({ error: "Request body too large." }, 413);
      }

      const rawText = bodyResult.text;
      let body: Record<string, unknown> = {};
      if (rawText.trim().length > 0) {
        try {
          const parsed = JSON.parse(rawText) as unknown;
          if (
            typeof parsed !== "object" ||
            parsed === null ||
            Array.isArray(parsed)
          ) {
            return jsonResponse({ error: "Invalid JSON body." }, 400);
          }
          body = parsed as Record<string, unknown>;
        } catch {
          return jsonResponse({ error: "Invalid JSON body." }, 400);
        }
      }

      const name = sanitizeRoomName(body.name);
      const description = sanitizeDescription(body.description);
      const rawHostNick = body.host_nickname ?? body.nickname ?? body.nick;
      const hostNickname =
        typeof rawHostNick === "string" && rawHostNick.trim().length > 0
          ? sanitizeNickname(rawHostNick)
          : "";

      const envMaxPlayers = Number(env.MAX_PLAYERS_PER_ROOM ?? "6");
      const maxPlayers = sanitizeMaxPlayers(body.max_players, envMaxPlayers);

      const password = sanitizePassword(body.password);
      const hasPassword = password.length > 0;
      let passwordSalt = "";
      let passwordHash = "";
      if (hasPassword) {
        const hashed = await hashPassword(password);
        passwordSalt = hashed.salt;
        passwordHash = hashed.hash;
      }

      const cf = (
        request as Request & {
          cf?: CfGeoHint & { colo?: unknown; clientTcpRtt?: unknown };
        }
      ).cf;
      const explicitRegion =
        typeof body.region === "string" &&
        isRegionCode(body.region.trim().toLowerCase());
      const { region, regionLabel } = resolveRegion(body.region, cf);
      const id = generateRoomId();
      const unlisted = body.unlisted === true;
      const hostToken = generateSalt();
      const hostTokenHash = await sha256Hex(hostToken);

      const roomInit: RoomInitPayload = {
        id,
        name,
        description,
        region,
        region_label: regionLabel,
        max_players: maxPlayers,
        password_salt: passwordSalt,
        password_hash: passwordHash,
        has_password: hasPassword,
        host_nickname: hostNickname,
        unlisted,
        host_token_hash: hostTokenHash,
        host_colo: sanitizeColo(cf?.colo),
      };

      // Only pass locationHint when the host explicitly picked a region.
      // For "auto" (and unlisted private rooms), omitting locationHint lets
      // Cloudflare spawn the Durable Object at/closest to the host's exact
      // edge PoP instead of scattering across a coarse continental hint.
      const roomStub = explicitRegion
        ? env.ROOM.get(env.ROOM.idFromName(id), { locationHint: region })
        : env.ROOM.get(env.ROOM.idFromName(id));
      const initRes = await roomStub.fetch("https://room.internal/init", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(roomInit),
      });

      if (!initRes.ok) {
        return withCors(initRes);
      }
      await initRes.body?.cancel();

      return jsonResponse(
        {
          id,
          name,
          region,
          region_label: regionLabel,
          ws_path: `/v1/rooms/${id}/ws`,
          unlisted,
          host_token: hostToken,
        },
        201,
      );
    }

    const wsMatch = pathname.match(ROOM_WS_PATH_REGEX);
    if (request.method === "GET" && wsMatch) {
      const roomId = wsMatch[1];
      if (!isValidRoomId(roomId)) {
        return jsonResponse({ error: "Invalid room ID." }, 400);
      }

      const upgrade = request.headers.get("Upgrade");
      if (!upgrade || upgrade.toLowerCase() !== "websocket") {
        return jsonResponse({ error: "Expected WebSocket upgrade." }, 426);
      }

      const wsAllowed = await checkIpRateLimit(
        request,
        wsUpgradeBuckets,
        RATE_LIMIT_MAX_WS_UPGRADES,
        Date.now(),
      );
      if (!wsAllowed) {
        return jsonResponse(
          { error: "Too many room connection attempts. Please wait a moment." },
          429,
          { "Retry-After": "60" },
        );
      }

      const wsCf = (
        request as Request & {
          cf?: { colo?: unknown; clientTcpRtt?: unknown };
        }
      ).cf;
      const forwardedHeaders = new Headers(request.headers);
      forwardedHeaders.delete("X-Uprising-Colo");
      forwardedHeaders.delete("X-Uprising-Tcp-Rtt");
      const clientColo = sanitizeColo(wsCf?.colo);
      if (clientColo !== "UNK") {
        forwardedHeaders.set("X-Uprising-Colo", clientColo);
      }
      const tcpRtt = sanitizeRttMs(wsCf?.clientTcpRtt);
      if (tcpRtt !== null) {
        forwardedHeaders.set("X-Uprising-Tcp-Rtt", String(tcpRtt));
      }
      const forwardedRequest = new Request(request, { headers: forwardedHeaders });

      const roomStub = env.ROOM.get(env.ROOM.idFromName(roomId));
      const res = await roomStub.fetch(forwardedRequest);
      if (res.status === 101) {
        return res;
      }
      return withCors(res);
    }

    return jsonResponse({ error: "Not found" }, 404);
  },
} satisfies ExportedHandler<Env>;
