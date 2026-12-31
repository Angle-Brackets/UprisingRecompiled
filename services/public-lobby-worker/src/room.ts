import { DurableObject } from "cloudflare:workers";
import {
  PROTOCOL_VERSION,
  constantTimeEqual,
  decodeClientBatch,
  encodeServerPacket,
  generateSalt,
  isBroadcastMac,
  macEquals,
  makeVirtualMac,
  parseMacAddress,
  sanitizeChat,
  sanitizeGame,
  sanitizeNickname,
  sanitizePassword,
  sha256Hex,
  verifyPassword,
} from "./protocol.js";
import {
  PING_SAMPLE_INTERVAL_MS,
  type RoomCloseReason,
  createInitialTelemetryState,
  emitClientConnectMetric,
  emitPingSampleMetric,
  emitRoomClosedMetric,
  ensureTelemetryState,
  recordPeerJoin,
  recordRelayedBatch,
  sanitizeColo,
  sanitizeRttMs,
} from "./telemetry.js";
import {
  base64DecodeStrict,
  validateAndCanonicalizeGem,
} from "./streetpass_validate.js";
import type {
  ClientAttachment,
  Env,
  MacAddress,
  MemberEntry,
  RoomConfig,
  RoomInitPayload,
  RoomSummary,
  RoomTelemetryState,
} from "./types.js";

const CONFIG_STORAGE_KEY = "config";
const INITIAL_EMPTY_GRACE_MS = 25_000;
const UNAUTH_TIMEOUT_MS = 6_000;
const HEARTBEAT_AFTER_JOIN_MS = 60_000;
const HEARTBEAT_ALARM_MS = 45_000;
const MAX_TEXT_FRAME_CHARS = 8192;
const MAX_PENDING_UNAUTH_SOCKETS = 16;
const MAX_PENDING_UNAUTH_PER_IP = 2;
const CONTROL_RATE_WINDOW_MS = 5_000;
const CONTROL_RATE_MAX_MSGS = 6;
const WRONG_PASSWORD_WINDOW_MS = 60_000;
const WRONG_PASSWORD_MAX_PER_IP = 5;
const MAX_WRONG_PASSWORD_IPS = 128;
const MAX_BANNED_IPS_PER_ROOM = 64;
const MAX_PACKETS_PER_SEC = 300;
const MAX_BYTES_PER_SEC = 262_144;
const MAX_PINGS_PER_SEC = 3;
const MAX_BAD_FRAMES_BEFORE_CLOSE = 10;
const UNLISTED_IDLE_TIMEOUT_MS = 60 * 60_000;

interface PeerTrafficCounter {
  sec: number;
  packets: number;
  bytes: number;
  pings: number;
  badFrames: number;
}

interface AuthenticatedPeer {
  ws: WebSocket;
  att: ClientAttachment & { authenticated: true; mac: MacAddress };
}

interface DirectoryUpsertResult {
  ok: boolean;
  status: number;
  errorBody?: string;
}

export class RoomDO extends DurableObject<Env> {
  private readonly handshaking = new WeakSet<WebSocket>();
  private readonly closedSockets = new WeakSet<WebSocket>();
  private readonly gemValidating = new WeakSet<WebSocket>();
  private readonly gemLastRelayAt = new WeakMap<WebSocket, number>();
  private readonly controlRateLimits = new WeakMap<WebSocket, number[]>();
  private readonly peerTraffic = new WeakMap<WebSocket, PeerTrafficCounter>();
  private wrongPasswordByIp = new Map<string, number[]>();
  private lastActivityAt = Date.now();
  private destroyed = false;
  private directoryQueue: Promise<unknown> = Promise.resolve();
  private telemetry: RoomTelemetryState | null = null;
  private telemetryDirty = false;
  private cachedMeta: { region: string; unlisted: boolean; hostColo: string } | null = null;

  private async hydrateTelemetry(): Promise<void> {
    if (this.telemetry !== null && this.cachedMeta !== null) {
      return;
    }
    const cfg = await this.loadConfig();
    if (!cfg) {
      return;
    }
    const stats = ensureTelemetryState(cfg);
    if (this.telemetry === null) {
      this.telemetry = stats;
    }
    this.cachedMeta = {
      region: cfg.region,
      unlisted: cfg.unlisted === true,
      hostColo: stats.host_colo,
    };
  }

  private enqueueDirectory<T>(fn: () => Promise<T>): Promise<T> {
    const next = this.directoryQueue.then(fn, fn);
    this.directoryQueue = next.then(
      () => undefined,
      () => undefined,
    );
    return next;
  }

  private getDirectoryStub(): DurableObjectStub {
    return this.env.DIRECTORY.get(this.env.DIRECTORY.idFromName("global"));
  }

  private async loadConfig(): Promise<RoomConfig | undefined> {
    return this.ctx.storage.get<RoomConfig>(CONFIG_STORAGE_KEY);
  }

  private async saveConfig(cfg: RoomConfig): Promise<void> {
    if (this.telemetry) {
      cfg.stats = this.telemetry;
      this.telemetryDirty = false;
    }
    await this.ctx.storage.put(CONFIG_STORAGE_KEY, cfg);
  }

  private getAttachment(ws: WebSocket): ClientAttachment {
    const raw = ws.deserializeAttachment() as ClientAttachment | null;
    if (raw && typeof raw === "object") {
      return raw;
    }
    return {
      authenticated: false,
      mac: null,
      nick: "",
      game: "",
      connectedAt: Date.now(),
    };
  }

  private isSocketOpen(ws: WebSocket): boolean {
    return (
      !this.closedSockets.has(ws) &&
      ws.readyState === WebSocket.READY_STATE_OPEN
    );
  }

  private getAuthenticatedPeers(excludeWs?: WebSocket): AuthenticatedPeer[] {
    const peers: AuthenticatedPeer[] = [];
    for (const ws of this.ctx.getWebSockets()) {
      if (excludeWs && ws === excludeWs) {
        continue;
      }
      if (!this.isSocketOpen(ws)) {
        continue;
      }
      const att = this.getAttachment(ws);
      if (att.authenticated && att.mac !== null) {
        peers.push({
          ws,
          att: att as ClientAttachment & {
            authenticated: true;
            mac: MacAddress;
          },
        });
      }
    }
    return peers;
  }

  private countPendingUnauthSockets(ipHash?: string): number {
    let count = 0;
    for (const ws of this.ctx.getWebSockets()) {
      if (!this.isSocketOpen(ws)) {
        continue;
      }
      const att = this.getAttachment(ws);
      if (!att.authenticated) {
        if (ipHash === undefined || att.ipHash === ipHash) {
          count++;
        }
      }
    }
    return count;
  }

  private getPeerTraffic(ws: WebSocket, now: number): PeerTrafficCounter {
    const sec = Math.floor(now / 1000);
    let counter = this.peerTraffic.get(ws);
    if (!counter) {
      counter = { sec, packets: 0, bytes: 0, pings: 0, badFrames: 0 };
      this.peerTraffic.set(ws, counter);
    } else if (counter.sec !== sec) {
      counter.sec = sec;
      counter.packets = 0;
      counter.bytes = 0;
      counter.pings = 0;
    }
    return counter;
  }

  private recordBadFrame(ws: WebSocket): void {
    const counter = this.getPeerTraffic(ws, Date.now());
    counter.badFrames += 1;
    if (counter.badFrames >= MAX_BAD_FRAMES_BEFORE_CLOSE) {
      this.refuseAndClose(ws, "Too many malformed frames.");
    }
  }

  private checkDirectoryCapacity(): Promise<DirectoryUpsertResult> {
    return this.enqueueDirectory(async () => {
      if (this.destroyed) {
        return { ok: true, status: 200 };
      }
      const stub = this.getDirectoryStub();
      const res = await stub.fetch("https://directory.internal/capacity", {
        method: "GET",
      });
      if (!res.ok) {
        const errorBody = await res.text();
        return { ok: false, status: res.status, errorBody };
      }
      await res.body?.cancel();
      return { ok: true, status: res.status };
    });
  }

  private getEarliestUnauthConnectedAt(excludeWs?: WebSocket): number | null {
    let earliest: number | null = null;
    for (const ws of this.ctx.getWebSockets()) {
      if (excludeWs && ws === excludeWs) {
        continue;
      }
      if (!this.isSocketOpen(ws)) {
        continue;
      }
      const att = this.getAttachment(ws);
      if (!att.authenticated) {
        if (earliest === null || att.connectedAt < earliest) {
          earliest = att.connectedAt;
        }
      }
    }
    return earliest;
  }

  private allowControlMessage(ws: WebSocket, now: number): boolean {
    const cutoff = now - CONTROL_RATE_WINDOW_MS;
    const existing = this.controlRateLimits.get(ws) ?? [];
    const recent = existing.filter((ts) => ts > cutoff);
    if (recent.length >= CONTROL_RATE_MAX_MSGS) {
      this.controlRateLimits.set(ws, recent);
      return false;
    }
    recent.push(now);
    this.controlRateLimits.set(ws, recent);
    return true;
  }

  private safeSend(
    ws: WebSocket,
    data: string | ArrayBuffer | ArrayBufferView,
  ): void {
    try {
      ws.send(data);
    } catch {
      // Peer socket broke; ignore so healthy peers are unaffected.
    }
  }

  private safeClose(ws: WebSocket, code = 1000, reason = ""): void {
    try {
      ws.close(code, reason);
    } catch {
      // Ignore already-closed sockets.
    }
  }

  private refuseAndClose(ws: WebSocket, reason: string): void {
    this.closedSockets.add(ws);
    this.safeSend(ws, JSON.stringify({ t: "refused", reason }));
    this.safeClose(ws, 1008, reason.slice(0, 120));
  }

  private buildMembersList(peers: AuthenticatedPeer[]): MemberEntry[] {
    return peers
      .slice()
      .sort((a, b) => a.att.mac[5] - b.att.mac[5])
      .map((peer) => ({
        nick: peer.att.nick,
        mac: peer.att.mac,
        game: peer.att.game,
      }));
  }

  private broadcastMembers(
    peers?: AuthenticatedPeer[],
    hostMac?: MacAddress | null,
  ): void {
    const activePeers = peers ?? this.getAuthenticatedPeers();
    const payload = JSON.stringify({
      t: "members",
      list: this.buildMembersList(activePeers),
      ...(hostMac !== undefined ? { host_mac: hostMac } : {}),
    });
    for (const peer of activePeers) {
      this.safeSend(peer.ws, payload);
    }
  }

  private upsertDirectory(
    cfg: RoomConfig,
    playerCount: number,
    now: number,
    readErrorBody = false,
  ): Promise<DirectoryUpsertResult> {
    if (cfg.unlisted) {
      return Promise.resolve({ ok: true, status: 200 });
    }
    return this.enqueueDirectory(async () => {
      if (this.destroyed) {
        return { ok: true, status: 200 };
      }
      const summary: RoomSummary = {
        id: cfg.id,
        name: cfg.name,
        description: cfg.description,
        region: cfg.region,
        region_label: cfg.region_label,
        host_nickname: cfg.host_nickname,
        has_password: cfg.has_password,
        player_count: playerCount,
        max_players: cfg.max_players,
        protocol_version: PROTOCOL_VERSION,
        created_at: cfg.created_at,
        updated_at: now,
      };
      const stub = this.getDirectoryStub();
      const res = await stub.fetch("https://directory.internal/upsert", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(summary),
      });
      if (!res.ok && readErrorBody) {
        const errorBody = await res.text();
        return { ok: false, status: res.status, errorBody };
      }
      await res.body?.cancel();
      return { ok: res.ok, status: res.status };
    });
  }

  private removeFromDirectory(roomId: string): Promise<void> {
    return this.enqueueDirectory(async () => {
      try {
        const stub = this.getDirectoryStub();
        const res = await stub.fetch("https://directory.internal/remove", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ id: roomId }),
        });
        await res.body?.cancel();
      } catch {
        // Best-effort cleanup; DirectoryDO's 120s stale TTL is a fallback safety net.
      }
    });
  }

  private async destroyRoom(
    cfg?: RoomConfig,
    reason: RoomCloseReason = "other",
  ): Promise<void> {
    const wasDestroyed = this.destroyed;
    this.destroyed = true;
    this.wrongPasswordByIp.clear();

    if (!wasDestroyed && cfg) {
      if (this.telemetry) {
        cfg.stats = this.telemetry;
      }
      emitRoomClosedMetric(this.env.ANALYTICS, cfg, reason, Date.now());
    }
    this.telemetry = null;
    this.telemetryDirty = false;
    this.cachedMeta = null;

    for (const ws of this.ctx.getWebSockets()) {
      this.closedSockets.add(ws);
      const att = this.getAttachment(ws);
      if (att.authenticated) {
        att.authenticated = false;
        att.mac = null;
        try {
          ws.serializeAttachment(att);
        } catch {
          // Ignore
        }
      }
      this.safeClose(ws, 1001, "Room closed.");
    }

    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();

    if (cfg?.id && cfg.unlisted !== true) {
      await this.removeFromDirectory(cfg.id);
    }
  }

  private async scheduleEarliestAlarm(targetMs: number): Promise<void> {
    const existing = await this.ctx.storage.getAlarm();
    if (existing === null || existing > targetMs) {
      await this.ctx.storage.setAlarm(targetMs);
    }
  }

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);

    if (request.method === "POST" && url.pathname === "/init") {
      let body: RoomInitPayload;
      try {
        body = (await request.json()) as RoomInitPayload;
      } catch {
        return Response.json({ error: "Invalid JSON" }, { status: 400 });
      }

      const existingCfg = await this.loadConfig();
      if (existingCfg?.active) {
        return Response.json(
          { error: "Room already initialized." },
          { status: 409 },
        );
      }

      const now = Date.now();
      const initialStats = createInitialTelemetryState(body.host_colo);
      const cfg: RoomConfig = {
        ...body,
        created_at: now,
        active: true,
        had_player: false,
        host_mac: null,
        ban_salt: generateSalt(),
        banned_ip_hashes: [],
        stats: initialStats,
      };

      if (!cfg.unlisted) {
        const dirRes = await this.checkDirectoryCapacity();
        if (!dirRes.ok) {
          return new Response(
            dirRes.errorBody ?? JSON.stringify({ error: "Directory rejected room." }),
            {
              status: dirRes.status,
              headers: { "Content-Type": "application/json" },
            },
          );
        }
      }

      this.destroyed = false;
      this.wrongPasswordByIp.clear();
      this.lastActivityAt = now;
      this.telemetry = initialStats;
      this.telemetryDirty = false;
      this.cachedMeta = {
        region: cfg.region,
        unlisted: cfg.unlisted === true,
        hostColo: initialStats.host_colo,
      };
      await this.saveConfig(cfg);
      await this.ctx.storage.setAlarm(now + INITIAL_EMPTY_GRACE_MS);

      return Response.json({ ok: true });
    }

    if (
      request.method === "GET" &&
      (url.pathname === "/ws" || url.pathname.endsWith("/ws"))
    ) {
      const upgrade = request.headers.get("Upgrade");
      if (!upgrade || upgrade.toLowerCase() !== "websocket") {
        return Response.json(
          { error: "Expected WebSocket upgrade." },
          { status: 426 },
        );
      }

      const initialCfg = await this.loadConfig();
      if (!initialCfg || !initialCfg.active || this.destroyed) {
        return Response.json(
          { error: "Room is closed or does not exist." },
          { status: 404 },
        );
      }

      const rawIp = request.headers.get("CF-Connecting-IP")?.trim() ?? "";
      const ipHash =
        rawIp.length > 0 && initialCfg.ban_salt
          ? await sha256Hex(`${initialCfg.ban_salt}:${rawIp}`)
          : "";

      // Re-validate active state, ban list, and unauth caps synchronously after async hashing
      // so concurrent upgrades or a concurrent destroyRoom() cannot race past limits.
      const cfg = await this.loadConfig();
      if (!cfg || !cfg.active || this.destroyed) {
        return Response.json(
          { error: "Room is closed or does not exist." },
          { status: 404 },
        );
      }
      if (ipHash && cfg.banned_ip_hashes?.includes(ipHash)) {
        return Response.json(
          { error: "You are banned from this room." },
          { status: 403 },
        );
      }
      if (this.countPendingUnauthSockets() >= MAX_PENDING_UNAUTH_SOCKETS) {
        return Response.json(
          { error: "Too many pending connections." },
          { status: 429 },
        );
      }
      if (
        ipHash &&
        this.countPendingUnauthSockets(ipHash) >= MAX_PENDING_UNAUTH_PER_IP
      ) {
        return Response.json(
          { error: "Too many pending connections from your address." },
          { status: 429 },
        );
      }

      const pair = new WebSocketPair();
      const client = pair[0];
      const server = pair[1];

      const wsCf = (
        request as Request & { cf?: { colo?: unknown; clientTcpRtt?: unknown } }
      ).cf;
      const clientColo = sanitizeColo(
        request.headers.get("X-Uprising-Colo") ?? wsCf?.colo,
      );
      const rawTcpRttHeader = request.headers.get("X-Uprising-Tcp-Rtt");
      const clientTcpRtt = sanitizeRttMs(
        rawTcpRttHeader !== null ? Number(rawTcpRttHeader) : wsCf?.clientTcpRtt,
      );

      const now = Date.now();
      const attachment: ClientAttachment = {
        authenticated: false,
        mac: null,
        nick: "",
        game: "",
        connectedAt: now,
        ipHash,
        colo: clientColo,
        tcpRttMs: clientTcpRtt,
      };

      this.ctx.acceptWebSocket(server);
      server.serializeAttachment(attachment);

      await this.scheduleEarliestAlarm(now + UNAUTH_TIMEOUT_MS);

      return new Response(null, { status: 101, webSocket: client });
    }

    return Response.json({ error: "Not found" }, { status: 404 });
  }

  async webSocketMessage(
    ws: WebSocket,
    message: string | ArrayBuffer,
  ): Promise<void> {
    if (this.destroyed || this.closedSockets.has(ws) || this.handshaking.has(ws)) {
      return;
    }

    const att = this.getAttachment(ws);

    if (typeof message === "string") {
      if (message.length > MAX_TEXT_FRAME_CHARS) {
        if (!att.authenticated) {
          this.refuseAndClose(ws, "Message too large.");
        } else {
          this.recordBadFrame(ws);
        }
        return;
      }

      let parsed: Record<string, unknown>;
      try {
        const raw = JSON.parse(message) as unknown;
        if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
          if (!att.authenticated) {
            this.refuseAndClose(ws, "Malformed handshake message.");
          } else {
            this.recordBadFrame(ws);
          }
          return;
        }
        parsed = raw as Record<string, unknown>;
      } catch {
        if (!att.authenticated) {
          this.refuseAndClose(ws, "Malformed JSON.");
        } else {
          this.recordBadFrame(ws);
        }
        return;
      }

      if (!att.authenticated) {
        await this.handleHello(ws, att, parsed);
        return;
      }

      await this.handleAuthenticatedText(ws, att, parsed);
      return;
    }

    if (message instanceof ArrayBuffer) {
      if (!att.authenticated || att.mac === null) {
        this.refuseAndClose(ws, "Expected hello handshake.");
        return;
      }
      if (this.telemetry === null) {
        await this.hydrateTelemetry();
      }
      this.handleBinaryBatch(ws, att.mac, new Uint8Array(message));
    }
  }

  private async handleHello(
    ws: WebSocket,
    att: ClientAttachment,
    msg: Record<string, unknown>,
  ): Promise<void> {
    this.handshaking.add(ws);
    try {
      if (msg.t !== "hello") {
        this.refuseAndClose(ws, "Expected hello handshake.");
        return;
      }

      const initialCfg = await this.loadConfig();
      if (!initialCfg || !initialCfg.active || this.destroyed) {
        this.refuseAndClose(ws, "Room is closed.");
        return;
      }

      if (
        att.ipHash &&
        initialCfg.banned_ip_hashes?.includes(att.ipHash)
      ) {
        this.refuseAndClose(ws, "You are banned from this room.");
        return;
      }

      if (msg.v !== PROTOCOL_VERSION) {
        this.refuseAndClose(ws, "Unsupported room protocol version.");
        return;
      }

      if (initialCfg.has_password) {
        const now = Date.now();
        const pwKey = att.ipHash || "local";
        const cutoff = now - WRONG_PASSWORD_WINDOW_MS;
        const recent = (this.wrongPasswordByIp.get(pwKey) ?? []).filter(
          (ts) => ts > cutoff,
        );
        if (recent.length >= WRONG_PASSWORD_MAX_PER_IP) {
          this.wrongPasswordByIp.set(pwKey, recent);
          this.refuseAndClose(
            ws,
            "Too many failed password attempts. Try again shortly.",
          );
          return;
        }

        const candidatePw = sanitizePassword(msg.pw);
        const valid = await verifyPassword(
          candidatePw,
          initialCfg.password_salt,
          initialCfg.password_hash,
        );
        if (!valid) {
          recent.push(Date.now());
          if (
            !this.wrongPasswordByIp.has(pwKey) &&
            this.wrongPasswordByIp.size >= MAX_WRONG_PASSWORD_IPS
          ) {
            const oldestKey = this.wrongPasswordByIp.keys().next().value;
            if (oldestKey !== undefined) {
              this.wrongPasswordByIp.delete(oldestKey);
            }
          }
          this.wrongPasswordByIp.set(pwKey, recent);
          this.refuseAndClose(ws, "Wrong room password.");
          return;
        }
        this.wrongPasswordByIp.delete(pwKey);
      }

      let claimedCreatorToken = false;
      if (
        typeof msg.host_token === "string" &&
        msg.host_token.length > 0 &&
        msg.host_token.length <= 128 &&
        initialCfg.host_token_hash
      ) {
        const providedHash = await sha256Hex(msg.host_token);
        claimedCreatorToken = constantTimeEqual(
          providedHash,
          initialCfg.host_token_hash,
        );
      }

      // Re-validate state after async password verification / storage reads.
      if (
        this.destroyed ||
        this.closedSockets.has(ws) ||
        ws.readyState !== WebSocket.READY_STATE_OPEN
      ) {
        return;
      }
      if (this.getAttachment(ws).authenticated) {
        return;
      }

      const cfg = await this.loadConfig();
      if (!cfg || !cfg.active || this.destroyed) {
        this.refuseAndClose(ws, "Room is closed.");
        return;
      }
      if (att.ipHash && cfg.banned_ip_hashes?.includes(att.ipHash)) {
        this.refuseAndClose(ws, "You are banned from this room.");
        return;
      }
      if (
        this.closedSockets.has(ws) ||
        ws.readyState !== WebSocket.READY_STATE_OPEN ||
        this.getAttachment(ws).authenticated
      ) {
        return;
      }

      const existingPeers = this.getAuthenticatedPeers(ws);
      if (existingPeers.length >= cfg.max_players) {
        this.refuseAndClose(ws, "Room is full.");
        return;
      }

      const nickname = sanitizeNickname(msg.nick);
      const lowerNick = nickname.toLowerCase();
      const duplicate = existingPeers.some(
        (peer) => peer.att.nick.toLowerCase() === lowerNick,
      );
      if (duplicate) {
        this.refuseAndClose(
          ws,
          "That nickname is already taken in this room.",
        );
        return;
      }

      const usedSlots = new Set<number>(
        existingPeers.map((peer) => peer.att.mac[5]),
      );
      let assignedSlot: number | null = null;
      for (let slot = 1; slot <= 6; slot++) {
        if (!usedSlots.has(slot)) {
          assignedSlot = slot;
          break;
        }
      }
      if (assignedSlot === null) {
        this.refuseAndClose(ws, "Room is full.");
        return;
      }

      const mac = makeVirtualMac(assignedSlot);
      att.authenticated = true;
      att.mac = mac;
      att.nick = nickname;
      att.game = "";
      ws.serializeAttachment(att);

      const now = Date.now();
      this.lastActivityAt = now;
      if (!cfg.had_player) {
        cfg.had_player = true;
      }
      if (claimedCreatorToken && cfg.host_token_hash) {
        cfg.host_nickname = nickname;
        cfg.host_mac = mac;
        cfg.host_token_hash = "";
      } else if (
        (existingPeers.length === 0 || !cfg.host_mac) &&
        !cfg.host_token_hash
      ) {
        cfg.host_nickname = nickname;
        cfg.host_mac = mac;
      }

      const allPeersAfterJoin = this.getAuthenticatedPeers();
      const stats = this.telemetry ?? ensureTelemetryState(cfg);
      this.telemetry = stats;
      recordPeerJoin(stats, allPeersAfterJoin.length);
      this.cachedMeta = {
        region: cfg.region,
        unlisted: cfg.unlisted === true,
        hostColo: stats.host_colo,
      };
      await this.saveConfig(cfg);

      emitClientConnectMetric(this.env.ANALYTICS, {
        region: cfg.region,
        unlisted: cfg.unlisted === true,
        clientColo: att.colo ?? "UNK",
        hostColo: stats.host_colo,
        tcpRttMs: att.tcpRttMs ?? null,
        playerCount: allPeersAfterJoin.length,
      });

      if (this.destroyed || !this.isSocketOpen(ws)) {
        return;
      }

      const isHost = cfg.host_mac !== null && cfg.host_mac !== undefined && macEquals(mac, cfg.host_mac);
      this.safeSend(
        ws,
        JSON.stringify({
          t: "welcome",
          mac,
          room: cfg.name,
          desc: cfg.description,
          region: cfg.region,
          region_label: cfg.region_label,
          is_host: isHost,
          host_mac: cfg.host_mac ?? null,
        }),
      );

      const allPeers = this.getAuthenticatedPeers();
      this.broadcastMembers(allPeers, cfg.host_mac ?? null);

      await this.upsertDirectory(cfg, allPeers.length, now);

      if (this.destroyed) {
        return;
      }

      const earliestUnauth = this.getEarliestUnauthConnectedAt();
      const baseDeadline = cfg.unlisted
        ? now + UNLISTED_IDLE_TIMEOUT_MS
        : now + HEARTBEAT_AFTER_JOIN_MS;
      const nextAlarm =
        earliestUnauth !== null
          ? Math.min(baseDeadline, earliestUnauth + UNAUTH_TIMEOUT_MS)
          : baseDeadline;
      await this.ctx.storage.setAlarm(nextAlarm);
    } finally {
      this.handshaking.delete(ws);
    }
  }

  private async handleAuthenticatedText(
    ws: WebSocket,
    att: ClientAttachment,
    msg: Record<string, unknown>,
  ): Promise<void> {
    switch (msg.t) {
      case "playing": {
        const nextGame = sanitizeGame(msg.game);
        if (nextGame === att.game) {
          return;
        }
        if (!this.allowControlMessage(ws, Date.now())) {
          return;
        }
        att.game = nextGame;
        ws.serializeAttachment(att);
        this.broadcastMembers();
        break;
      }
      case "chat": {
        const clean = sanitizeChat(msg.text);
        if (clean === null) {
          return;
        }
        if (!this.allowControlMessage(ws, Date.now())) {
          return;
        }
        const payload = JSON.stringify({
          t: "chat",
          from: att.nick,
          text: clean,
        });
        for (const peer of this.getAuthenticatedPeers()) {
          this.safeSend(peer.ws, payload);
        }
        break;
      }
      case "ping": {
        if (typeof msg.n === "number" && Number.isFinite(msg.n)) {
          const now = Date.now();
          const counter = this.getPeerTraffic(ws, now);
          if (counter.pings >= MAX_PINGS_PER_SEC) {
            return;
          }
          counter.pings += 1;
          this.safeSend(ws, JSON.stringify({ t: "pong", n: msg.n }));

          const wsRttMs = sanitizeRttMs(msg.rtt_ms);
          if (
            wsRttMs !== null &&
            (!att.lastPingMetricAt ||
              now - att.lastPingMetricAt >= PING_SAMPLE_INTERVAL_MS)
          ) {
            att.lastPingMetricAt = now;
            try {
              ws.serializeAttachment(att);
            } catch {
              // Ignore
            }
            if (this.cachedMeta === null) {
              await this.hydrateTelemetry();
            }
            if (this.cachedMeta) {
              emitPingSampleMetric(this.env.ANALYTICS, {
                region: this.cachedMeta.region,
                unlisted: this.cachedMeta.unlisted,
                clientColo: att.colo ?? "UNK",
                hostColo: this.cachedMeta.hostColo,
                wsRttMs,
                playerCount: this.getAuthenticatedPeers().length,
              });
            }
          }
        }
        break;
      }
      case "kick": {
        await this.handleKick(ws, att, msg);
        break;
      }
      case "streetpass_gem": {
        const now = Date.now();
        // Validate frame shape first so malformed bursts always hit recordBadFrame.
        if (
          msg.v !== 1 ||
          typeof msg.gem_b64 !== "string" ||
          msg.gem_b64.length === 0 ||
          msg.gem_b64.length > 6_000
        ) {
          this.recordBadFrame(ws);
          return;
        }
        const decoded = base64DecodeStrict(msg.gem_b64);
        if (decoded === null) {
          this.recordBadFrame(ws);
          return;
        }
        if (!this.allowControlMessage(ws, now)) {
          return;
        }
        const prevRelay = Math.max(
          att.lastGemRelayAt ?? 0,
          this.gemLastRelayAt.get(ws) ?? 0,
        );
        if (prevRelay > 0 && now - prevRelay < 30_000) {
          return;
        }
        if (this.gemValidating.has(ws)) {
          return;
        }
        this.gemValidating.add(ws);
        let checked: Awaited<ReturnType<typeof validateAndCanonicalizeGem>>;
        try {
          checked = await validateAndCanonicalizeGem(decoded);
        } finally {
          this.gemValidating.delete(ws);
        }
        if (!checked.ok) {
          this.recordBadFrame(ws);
          return;
        }
        if (this.destroyed || this.closedSockets.has(ws)) {
          return;
        }
        // Re-read attachment after await so concurrent kicks/disconnects/updates are not clobbered.
        const latestAtt = this.getAttachment(ws);
        if (!latestAtt.authenticated || latestAtt.mac === null) {
          return;
        }
        const relayNow = Date.now();
        this.gemLastRelayAt.set(ws, relayNow);
        latestAtt.lastGemRelayAt = relayNow;
        try {
          ws.serializeAttachment(latestAtt);
        } catch {
          // Ignore if socket already closing.
        }
        const payload = JSON.stringify({
          t: "streetpass_gem",
          v: 1,
          from_mac: latestAtt.mac,
          from_nick: latestAtt.nick,
          gem_b64: checked.gem.canonicalB64,
        });
        for (const peer of this.getAuthenticatedPeers(ws)) {
          this.safeSend(peer.ws, payload);
        }
        break;
      }
      default:
        break;
    }
  }

  private async handleKick(
    ws: WebSocket,
    att: ClientAttachment,
    msg: Record<string, unknown>,
  ): Promise<void> {
    if (!att.authenticated || att.mac === null) {
      return;
    }
    if (!this.allowControlMessage(ws, Date.now())) {
      return;
    }

    const targetMac = parseMacAddress(msg.mac);
    if (!targetMac || macEquals(targetMac, att.mac)) {
      return;
    }

    const cfg = await this.loadConfig();
    if (!cfg || !cfg.active || this.destroyed) {
      return;
    }
    if (!cfg.host_mac || !macEquals(att.mac, cfg.host_mac)) {
      return;
    }

    const target = this.getAuthenticatedPeers(ws).find((peer) =>
      macEquals(peer.att.mac, targetMac),
    );
    if (!target) {
      return;
    }

    const ban = msg.ban === true;
    const targetNick = target.att.nick;
    if (
      ban &&
      target.att.ipHash &&
      target.att.ipHash.length > 0 &&
      target.att.ipHash !== att.ipHash
    ) {
      const banned = cfg.banned_ip_hashes ?? [];
      if (
        !banned.includes(target.att.ipHash) &&
        banned.length < MAX_BANNED_IPS_PER_ROOM
      ) {
        banned.push(target.att.ipHash);
        cfg.banned_ip_hashes = banned;
        await this.saveConfig(cfg);
      }
    }

    const clearedAtt: ClientAttachment = {
      ...target.att,
      authenticated: false,
      mac: null,
    };
    try {
      target.ws.serializeAttachment(clearedAtt);
    } catch {
      // Ignore if socket already closing.
    }

    this.refuseAndClose(
      target.ws,
      ban
        ? "You were banned from this room."
        : "You were kicked from this room.",
    );

    const remainingPeers = this.getAuthenticatedPeers();
    this.broadcastMembers(remainingPeers, cfg.host_mac ?? null);

    const notice = JSON.stringify({
      t: "system",
      text: ban
        ? `${targetNick} was banned by the host.`
        : `${targetNick} was kicked by the host.`,
    });
    for (const peer of remainingPeers) {
      this.safeSend(peer.ws, notice);
    }

    await this.upsertDirectory(cfg, remainingPeers.length, Date.now());
  }

  private handleBinaryBatch(
    senderWs: WebSocket,
    srcMac: MacAddress,
    frame: Uint8Array,
  ): void {
    const entries = decodeClientBatch(frame);
    if (!entries) {
      this.recordBadFrame(senderWs);
      return;
    }

    const now = Date.now();
    this.lastActivityAt = now;
    const counter = this.getPeerTraffic(senderWs, now);
    if (
      counter.packets + entries.length > MAX_PACKETS_PER_SEC ||
      counter.bytes + frame.byteLength > MAX_BYTES_PER_SEC
    ) {
      return;
    }
    counter.packets += entries.length;
    counter.bytes += frame.byteLength;

    const otherPeers = this.getAuthenticatedPeers(senderWs);
    if (otherPeers.length === 0) {
      return;
    }

    if (this.telemetry) {
      recordRelayedBatch(this.telemetry, entries.length, frame.byteLength, now);
      this.telemetryDirty = true;
    }

    for (const entry of entries) {
      // Block WifiPacketType::StreetPass (0x81) on public WS binary batches so
      // clients cannot bypass streetpass_gem JSON validation & cooldown.
      if (entry.payload.length > 0 && entry.payload[0] === 0x81) {
        this.recordBadFrame(senderWs);
        continue;
      }
      const encoded = encodeServerPacket(srcMac, entry.payload);
      if (isBroadcastMac(entry.destMac)) {
        for (const peer of otherPeers) {
          this.safeSend(peer.ws, encoded);
        }
      } else {
        for (const peer of otherPeers) {
          if (macEquals(peer.att.mac, entry.destMac)) {
            this.safeSend(peer.ws, encoded);
            break;
          }
        }
      }
    }
  }

  private async handleDisconnect(ws: WebSocket): Promise<void> {
    if (this.closedSockets.has(ws)) {
      return;
    }
    this.closedSockets.add(ws);

    const att = this.getAttachment(ws);
    const wasAuthenticated = att.authenticated;
    const prevMac = att.mac;

    if (wasAuthenticated) {
      att.authenticated = false;
      att.mac = null;
      try {
        ws.serializeAttachment(att);
      } catch {
        // Socket already torn down
      }
    }

    this.safeClose(ws, 1000, "");

    if (!wasAuthenticated || this.destroyed) {
      return;
    }

    const cfg = await this.loadConfig();
    if (!cfg || !cfg.active || this.destroyed) {
      return;
    }

    const remainingPeers = this.getAuthenticatedPeers(ws);
    if (remainingPeers.length === 0) {
      cfg.active = false;
      await this.destroyRoom(cfg, "empty");
      return;
    }

    const wasHost =
      cfg.host_mac !== null && cfg.host_mac !== undefined
        ? prevMac !== null && macEquals(prevMac, cfg.host_mac)
        : att.nick === cfg.host_nickname;
    if (wasHost) {
      const nextHost = remainingPeers
        .slice()
        .sort((a, b) => a.att.connectedAt - b.att.connectedAt)[0];
      if (nextHost) {
        cfg.host_nickname = nextHost.att.nick;
        cfg.host_mac = nextHost.att.mac;
        await this.saveConfig(cfg);
      }
    }

    if (this.destroyed) {
      return;
    }

    this.broadcastMembers(remainingPeers, cfg.host_mac ?? null);
    await this.upsertDirectory(cfg, remainingPeers.length, Date.now());
  }

  async webSocketClose(
    ws: WebSocket,
    _code: number,
    _reason: string,
    _wasClean: boolean,
  ): Promise<void> {
    await this.handleDisconnect(ws);
  }

  async webSocketError(ws: WebSocket, _error: unknown): Promise<void> {
    await this.handleDisconnect(ws);
  }

  async alarm(): Promise<void> {
    if (this.destroyed) {
      return;
    }
    const now = Date.now();
    const cfg = await this.loadConfig();
    if (!cfg || !cfg.active) {
      await this.destroyRoom(cfg, "other");
      return;
    }

    let earliestRemainingUnauth: number | null = null;
    for (const ws of this.ctx.getWebSockets()) {
      if (!this.isSocketOpen(ws)) {
        continue;
      }
      const att = this.getAttachment(ws);
      if (!att.authenticated) {
        if (now - att.connectedAt >= UNAUTH_TIMEOUT_MS) {
          this.refuseAndClose(ws, "Handshake timed out.");
        } else if (
          earliestRemainingUnauth === null ||
          att.connectedAt < earliestRemainingUnauth
        ) {
          earliestRemainingUnauth = att.connectedAt;
        }
      }
    }

    const authPeers = this.getAuthenticatedPeers();
    if (authPeers.length === 0) {
      const graceDeadline = cfg.created_at + INITIAL_EMPTY_GRACE_MS;
      if (!cfg.had_player && now < graceDeadline) {
        const nextAlarm =
          earliestRemainingUnauth !== null
            ? Math.min(graceDeadline, earliestRemainingUnauth + UNAUTH_TIMEOUT_MS)
            : graceDeadline;
        await this.ctx.storage.setAlarm(nextAlarm);
        return;
      }

      cfg.active = false;
      await this.destroyRoom(cfg, cfg.had_player ? "empty" : "grace_expired");
      return;
    }

    if (this.telemetryDirty && this.telemetry) {
      await this.saveConfig(cfg);
    }

    if (cfg.unlisted) {
      if (now - this.lastActivityAt >= UNLISTED_IDLE_TIMEOUT_MS) {
        cfg.active = false;
        await this.destroyRoom(cfg, "idle");
        return;
      }
      const nextIdle = this.lastActivityAt + UNLISTED_IDLE_TIMEOUT_MS;
      const nextAlarm =
        earliestRemainingUnauth !== null
          ? Math.min(nextIdle, earliestRemainingUnauth + UNAUTH_TIMEOUT_MS)
          : nextIdle;
      await this.ctx.storage.setAlarm(nextAlarm);
      return;
    }

    await this.upsertDirectory(cfg, authPeers.length, now);
    if (this.destroyed) {
      return;
    }

    const nextAlarm =
      earliestRemainingUnauth !== null
        ? Math.min(
            now + HEARTBEAT_ALARM_MS,
            earliestRemainingUnauth + UNAUTH_TIMEOUT_MS,
          )
        : now + HEARTBEAT_ALARM_MS;
    await this.ctx.storage.setAlarm(nextAlarm);
  }
}
