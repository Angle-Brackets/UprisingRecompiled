import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import WebSocket from "ws";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const WORKER_DIR = path.resolve(__dirname, "..");
const PORT = 8787;
const BASE_HTTP = `http://127.0.0.1:${PORT}`;
const BASE_WS = `ws://127.0.0.1:${PORT}`;

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function encodeClientBatch(entries) {
  let total = 2;
  for (const e of entries) {
    total += 8 + e.payload.length;
  }
  const out = new Uint8Array(total);
  out[0] = 0x01;
  out[1] = entries.length;
  let offset = 2;
  for (const e of entries) {
    for (let i = 0; i < 6; i++) out[offset + i] = e.destMac[i];
    const len = e.payload.length;
    out[offset + 6] = len & 0xff;
    out[offset + 7] = (len >> 8) & 0xff;
    out.set(e.payload, offset + 8);
    offset += 8 + len;
  }
  return out;
}

function decodeServerPacket(buf) {
  const bytes = new Uint8Array(buf);
  assert.equal(bytes[0], 0x02, "Expected 0x02 server packet prefix");
  const srcMac = Array.from(bytes.subarray(1, 7));
  const len = bytes[7] | (bytes[8] << 8);
  assert.equal(9 + len, bytes.byteLength, "Unexpected server packet length");
  const payload = bytes.subarray(9, 9 + len);
  return { srcMac, payload };
}

function expectWsUpgradeStatus(wsPath, expectedStatus) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(`${BASE_WS}${wsPath}`);
    let settled = false;
    ws.once("unexpected-response", (_req, res) => {
      settled = true;
      res.resume();
      try {
        assert.equal(
          res.statusCode,
          expectedStatus,
          `Expected HTTP ${expectedStatus} on WS upgrade to ${wsPath}, got ${res.statusCode}`,
        );
        resolve();
      } catch (err) {
        reject(err);
      } finally {
        ws.terminate();
      }
    });
    ws.once("open", () => {
      if (!settled) {
        settled = true;
        ws.terminate();
        reject(
          new Error(
            `Expected HTTP ${expectedStatus} on WS upgrade to ${wsPath}, but socket opened`,
          ),
        );
      }
    });
    ws.once("error", (err) => {
      if (!settled) {
        settled = true;
        reject(err);
      }
    });
  });
}

class TestClient {
  constructor(ws) {
    this.ws = ws;
    this.queue = [];
    this.waiters = [];
    this.closed = false;
    this.closeInfo = null;

    ws.on("message", (data, isBinary) => {
      const item = isBinary
        ? { type: "binary", data: new Uint8Array(data) }
        : { type: "json", data: JSON.parse(data.toString("utf8")) };
      if (this.waiters.length > 0) {
        const resolve = this.waiters.shift();
        resolve(item);
      } else {
        this.queue.push(item);
      }
    });

    ws.on("close", (code, reason) => {
      this.closed = true;
      this.closeInfo = { code, reason: reason.toString("utf8") };
    });
  }

  static connect(wsPath) {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(`${BASE_WS}${wsPath}`);
      ws.once("open", () => resolve(new TestClient(ws)));
      ws.once("error", reject);
    });
  }

  sendJson(obj) {
    this.ws.send(JSON.stringify(obj));
  }

  sendBinary(bytes) {
    this.ws.send(bytes, { binary: true });
  }

  nextMessage(timeoutMs = 5000) {
    if (this.queue.length > 0) {
      return Promise.resolve(this.queue.shift());
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const idx = this.waiters.indexOf(onMsg);
        if (idx >= 0) this.waiters.splice(idx, 1);
        reject(new Error(`Timed out waiting for WS message (${timeoutMs}ms)`));
      }, timeoutMs);
      const onMsg = (msg) => {
        clearTimeout(timer);
        resolve(msg);
      };
      this.waiters.push(onMsg);
    });
  }

  async nextJson(expectedType, timeoutMs = 5000) {
    const deadline = Date.now() + timeoutMs;
    while (true) {
      const remaining = Math.max(50, deadline - Date.now());
      const msg = await this.nextMessage(remaining);
      if (msg.type === "json") {
        if (!expectedType || msg.data.t === expectedType) {
          return msg.data;
        }
      }
      if (Date.now() >= deadline) {
        throw new Error(`Timed out waiting for JSON message t=${expectedType}`);
      }
    }
  }

  async expectNoMessage(waitMs = 250) {
    if (this.queue.length > 0) {
      throw new Error(
        `Expected no message, but queue already has: ${JSON.stringify(this.queue[0])}`,
      );
    }
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const idx = this.waiters.indexOf(onMsg);
        if (idx >= 0) this.waiters.splice(idx, 1);
        resolve();
      }, waitMs);
      const onMsg = (msg) => {
        clearTimeout(timer);
        reject(
          new Error(`Expected no message, but received: ${JSON.stringify(msg)}`),
        );
      };
      this.waiters.push(onMsg);
    });
  }

  async nextBinary(timeoutMs = 5000) {
    const deadline = Date.now() + timeoutMs;
    while (true) {
      const remaining = Math.max(50, deadline - Date.now());
      const msg = await this.nextMessage(remaining);
      if (msg.type === "binary") {
        return msg.data;
      }
      if (Date.now() >= deadline) {
        throw new Error("Timed out waiting for binary message");
      }
    }
  }

  waitClose(timeoutMs = 5000) {
    if (this.closed) return Promise.resolve(this.closeInfo);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(
        () => reject(new Error("Timed out waiting for WS close")),
        timeoutMs,
      );
      this.ws.once("close", (code, reason) => {
        clearTimeout(timer);
        resolve({ code, reason: reason.toString("utf8") });
      });
    });
  }

  async close() {
    if (!this.closed) {
      this.ws.close();
      await this.waitClose();
    }
  }
}

async function waitForHealth(timeoutMs = 30000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`${BASE_HTTP}/v1/health`);
      if (res.ok) {
        const json = await res.json();
        if (json.ok === true) return json;
      }
    } catch {
      // Still starting
    }
    await sleep(300);
  }
  throw new Error("wrangler dev did not become healthy in time");
}

async function runTests() {
  const wranglerLogs = [];
  const wranglerBin = path.join(WORKER_DIR, "node_modules", ".bin", "wrangler");
  const proc = spawn(
    wranglerBin,
    ["dev", "--port", String(PORT), "--ip", "127.0.0.1"],
    {
      cwd: WORKER_DIR,
      detached: true,
      stdio: ["ignore", "pipe", "pipe"],
      env: { ...process.env, CI: "1" },
    },
  );

  proc.stdout.on("data", (d) => wranglerLogs.push(d.toString()));
  proc.stderr.on("data", (d) => wranglerLogs.push(d.toString()));

  try {
    console.log("[e2e] Starting wrangler dev on port", PORT);
    const health = await waitForHealth();
    assert.deepEqual(health, { ok: true, protocol_version: 2 });
    console.log("[e2e] /v1/health OK:", health);

    // Check CORS preflight & 404
    const optRes = await fetch(`${BASE_HTTP}/v1/rooms`, { method: "OPTIONS" });
    assert.equal(optRes.status, 204);
    assert.equal(optRes.headers.get("access-control-allow-origin"), "*");

    const notFoundRes = await fetch(`${BASE_HTTP}/v1/does-not-exist`);
    assert.equal(notFoundRes.status, 404);

    // Check invalid room ID rejected
    const badWsRes = await fetch(`${BASE_HTTP}/v1/rooms/bad_id/ws`);
    assert.equal(badWsRes.status, 400);

    // H2: Nonexistent valid-format room returns 404 on WS upgrade (no DO alarm/room created)
    await expectWsUpgradeStatus("/v1/rooms/rm_deadbeef01234567/ws", 404);
    const listBeforeCreate = await (await fetch(`${BASE_HTTP}/v1/rooms`)).json();
    assert.equal(
      listBeforeCreate.rooms.find((r) => r.id === "rm_deadbeef01234567"),
      undefined,
    );
    console.log("[e2e] Nonexistent room 404 without DO creation OK");

    // M7: Oversized POST /v1/rooms body rejected with 413
    const oversizedRes = await fetch(`${BASE_HTTP}/v1/rooms`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name: "Big", description: "x".repeat(9000) }),
    });
    assert.equal(oversizedRes.status, 413);
    console.log("[e2e] Oversized POST /v1/rooms 413 OK");

    // 1. Create a password-protected room
    const createRes = await fetch(`${BASE_HTTP}/v1/rooms`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        name: "Skyworld Arena",
        description: "Light vs Dark 3v3",
        region: "wnam",
        max_players: 2,
        password: "palutena-secret",
        host_nickname: "Pit",
      }),
    });
    assert.equal(createRes.status, 201);
    assert.equal(createRes.headers.get("access-control-allow-origin"), "*");
    const created = await createRes.json();
    assert.match(created.id, /^rm_[0-9a-f]{16}$/);
    assert.equal(created.name, "Skyworld Arena");
    assert.equal(created.region, "wnam");
    assert.equal(created.region_label, "NA-West");
    assert.equal(created.ws_path, `/v1/rooms/${created.id}/ws`);
    console.log("[e2e] Created room:", created.id);

    // L14: Room at 0 players should be hidden from GET /v1/rooms during grace window
    const listZeroRes = await fetch(`${BASE_HTTP}/v1/rooms`);
    assert.equal(listZeroRes.status, 200);
    const listZero = await listZeroRes.json();
    assert.equal(
      listZero.rooms.find((r) => r.id === created.id),
      undefined,
      "Empty 0-player room should be hidden from /v1/rooms",
    );
    console.log("[e2e] Empty 0/2 room hidden from /v1/rooms OK");

    // 2. Test wrong password refusal
    const badPwClient = await TestClient.connect(created.ws_path);
    badPwClient.sendJson({
      t: "hello",
      v: 2,
      nick: "Viridi",
      pw: "wrong-password",
    });
    const refusedPw = await badPwClient.nextJson("refused");
    assert.equal(refusedPw.reason, "Wrong room password.");
    await badPwClient.waitClose();
    console.log("[e2e] Wrong password refusal OK");

    // 3. Test wrong protocol version refusal
    const badVerClient = await TestClient.connect(created.ws_path);
    badVerClient.sendJson({
      t: "hello",
      v: 1,
      nick: "Viridi",
      pw: "palutena-secret",
    });
    const refusedVer = await badVerClient.nextJson("refused");
    assert.equal(refusedVer.reason, "Unsupported room protocol version.");
    await badVerClient.waitClose();
    console.log("[e2e] Wrong protocol version refusal OK");

    // 4. Connect Client 1 ("Pit")
    const c1 = await TestClient.connect(created.ws_path);
    c1.sendJson({
      t: "hello",
      v: 2,
      nick: "Pit",
      pw: "palutena-secret",
    });
    const w1 = await c1.nextJson("welcome");
    assert.deepEqual(w1.mac, [0x02, 0x5a, 0x4b, 0x00, 0x00, 1]);
    assert.equal(w1.room, "Skyworld Arena");
    assert.equal(w1.desc, "Light vs Dark 3v3");
    assert.equal(w1.region, "wnam");
    assert.equal(w1.region_label, "NA-West");

    const m1Initial = await c1.nextJson("members");
    assert.deepEqual(m1Initial.list, [
      { nick: "Pit", mac: [0x02, 0x5a, 0x4b, 0x00, 0x00, 1], game: "" },
    ]);
    console.log("[e2e] Client 1 joined with MAC", w1.mac);

    // L14: Room now appears in GET /v1/rooms with player_count = 1
    await sleep(100);
    const list1 = await (await fetch(`${BASE_HTTP}/v1/rooms`)).json();
    const listedRoom = list1.rooms.find((r) => r.id === created.id);
    assert.ok(listedRoom, "Room should appear in /v1/rooms once creator joins");
    assert.equal(listedRoom.has_password, true);
    assert.equal(listedRoom.player_count, 1);
    assert.equal(listedRoom.max_players, 2);
    assert.equal(listedRoom.region_label, "NA-West");
    assert.equal("password_hash" in listedRoom, false);
    assert.equal("password_salt" in listedRoom, false);
    console.log("[e2e] Room visible in /v1/rooms at 1/2 OK");

    // 5. Test duplicate nickname (case-insensitive) refusal
    const dupClient = await TestClient.connect(created.ws_path);
    dupClient.sendJson({
      t: "hello",
      v: 2,
      nick: "pIt",
      pw: "palutena-secret",
    });
    const refusedDup = await dupClient.nextJson("refused");
    assert.equal(
      refusedDup.reason,
      "That nickname is already taken in this room.",
    );
    await dupClient.waitClose();
    console.log("[e2e] Duplicate nickname refusal OK");

    // 6. Connect Client 2 ("DarkPit")
    const c2 = await TestClient.connect(created.ws_path);
    c2.sendJson({
      t: "hello",
      v: 2,
      nick: "DarkPit",
      pw: "palutena-secret",
    });
    const w2 = await c2.nextJson("welcome");
    assert.deepEqual(w2.mac, [0x02, 0x5a, 0x4b, 0x00, 0x00, 2]);

    const m2Join = await c2.nextJson("members");
    const m1AfterC2 = await c1.nextJson("members");
    assert.equal(m2Join.list.length, 2);
    assert.equal(m1AfterC2.list.length, 2);
    console.log("[e2e] Client 2 joined with MAC", w2.mac);

    // Verify /v1/rooms shows player_count = 2
    await sleep(100);
    const list2 = await (await fetch(`${BASE_HTTP}/v1/rooms`)).json();
    const roomWith2 = list2.rooms.find((r) => r.id === created.id);
    assert.equal(roomWith2.player_count, 2);

    // 7. Test room capacity refusal (max_players = 2)
    const fullClient = await TestClient.connect(created.ws_path);
    fullClient.sendJson({
      t: "hello",
      v: 2,
      nick: "Palutena",
      pw: "palutena-secret",
    });
    const refusedFull = await fullClient.nextJson("refused");
    assert.equal(refusedFull.reason, "Room is full.");
    await fullClient.waitClose();
    console.log("[e2e] Room full refusal OK");

    // 8. Test `playing` update & M10 redundant broadcast suppression
    c1.sendJson({ t: "playing", game: "Kid Icarus: Uprising" });
    const m1Playing = await c1.nextJson("members");
    const m2Playing = await c2.nextJson("members");
    assert.equal(m1Playing.list[0].game, "Kid Icarus: Uprising");
    assert.equal(m2Playing.list[0].game, "Kid Icarus: Uprising");

    // Sending identical `playing` again should NOT produce a broadcast
    c1.sendJson({ t: "playing", game: "Kid Icarus: Uprising" });
    await c2.expectNoMessage(250);
    console.log("[e2e] Playing update & redundant suppression OK");

    // 9. Test `chat` broadcast & M10 control rate limit (6 msgs / 5s per socket)
    // c1 already used 1 token for `playing`; send 5 chats (all allowed) + 2 excess (dropped)
    for (let i = 1; i <= 5; i++) {
      c1.sendJson({ t: "chat", text: `  msg ${i}  ` });
      const ch1 = await c1.nextJson("chat");
      const ch2 = await c2.nextJson("chat");
      assert.deepEqual(ch1, { t: "chat", from: "Pit", text: `msg ${i}` });
      assert.deepEqual(ch2, { t: "chat", from: "Pit", text: `msg ${i}` });
    }
    c1.sendJson({ t: "chat", text: "throttled 1" });
    c1.sendJson({ t: "chat", text: "throttled 2" });
    await c2.expectNoMessage(250);
    console.log("[e2e] Chat broadcast & control rate limiting OK");

    // 10. Test `ping` / `pong`
    c2.sendJson({ t: "ping", n: 42 });
    const pong = await c2.nextJson("pong");
    assert.deepEqual(pong, { t: "pong", n: 42 });
    console.log("[e2e] Ping/Pong OK");

    // 11. Test batched 0x01 binary frames (1 broadcast + 1 unicast) -> 0x02 stamped frames
    const broadcastPayload = new Uint8Array([0x11, 0x22, 0x33, 0x44]);
    const unicastPayload = new Uint8Array([0xaa, 0xbb, 0xcc]);
    const batchFrame = encodeClientBatch([
      {
        destMac: [0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        payload: broadcastPayload,
      },
      {
        destMac: w2.mac,
        payload: unicastPayload,
      },
    ]);
    c1.sendBinary(batchFrame);

    const rx1 = decodeServerPacket(await c2.nextBinary());
    const rx2 = decodeServerPacket(await c2.nextBinary());
    assert.deepEqual(rx1.srcMac, w1.mac);
    assert.deepEqual(Array.from(rx1.payload), [0x11, 0x22, 0x33, 0x44]);
    assert.deepEqual(rx2.srcMac, w1.mac);
    assert.deepEqual(Array.from(rx2.payload), [0xaa, 0xbb, 0xcc]);

    // Reverse unicast C2 -> C1
    const replyPayload = new Uint8Array([0xde, 0xad, 0xbe, 0xef]);
    c2.sendBinary(encodeClientBatch([{ destMac: w1.mac, payload: replyPayload }]));
    const rxBack = decodeServerPacket(await c1.nextBinary());
    assert.deepEqual(rxBack.srcMac, w2.mac);
    assert.deepEqual(Array.from(rxBack.payload), [0xde, 0xad, 0xbe, 0xef]);
    console.log("[e2e] Binary 0x01 batch -> 0x02 stamped broadcast & unicast OK");

    // H2: Test pending unauthenticated socket cap (16 allowed, 17th gets 429)
    const pendingClients = [];
    for (let i = 0; i < 16; i++) {
      pendingClients.push(await TestClient.connect(created.ws_path));
    }
    await expectWsUpgradeStatus(created.ws_path, 429);
    for (const pc of pendingClients) {
      await pc.close();
    }
    console.log("[e2e] Pending unauthenticated socket cap (429) OK");

    // 12. Disconnect Client 1, verify Client 2 gets updated members & count=1
    await c1.close();
    const m2AfterC1Left = await c2.nextJson("members");
    assert.equal(m2AfterC1Left.list.length, 1);
    assert.equal(m2AfterC1Left.list[0].nick, "DarkPit");

    await sleep(150);
    const list3 = await (await fetch(`${BASE_HTTP}/v1/rooms`)).json();
    const roomWith1 = list3.rooms.find((r) => r.id === created.id);
    assert.equal(roomWith1.player_count, 1);
    assert.equal(roomWith1.host_nickname, "DarkPit");
    console.log("[e2e] Client 1 disconnect update OK");

    // 13. Connect Client 3 and verify slot 1 MAC reuse
    const c3 = await TestClient.connect(created.ws_path);
    c3.sendJson({
      t: "hello",
      v: 2,
      nick: "Palutena",
      pw: "palutena-secret",
    });
    const w3 = await c3.nextJson("welcome");
    assert.deepEqual(w3.mac, [0x02, 0x5a, 0x4b, 0x00, 0x00, 1]);
    await c3.nextJson("members");
    await c2.nextJson("members");
    console.log("[e2e] Virtual MAC slot reuse OK");

    // 14. Disconnect remaining clients, verify room automatically unlists
    await c3.close();
    await c2.nextJson("members");
    await c2.close();
    await sleep(200);
    const list4 = await (await fetch(`${BASE_HTTP}/v1/rooms`)).json();
    const gone = list4.rooms.find((r) => r.id === created.id);
    assert.equal(gone, undefined, "Room should be unlisted after last player leaves");
    console.log("[e2e] Room auto-unlisted when empty OK");

    // H2: Joining the closed room returns HTTP 404 on WebSocket upgrade
    await expectWsUpgradeStatus(created.ws_path, 404);
    console.log("[e2e] Closed room HTTP 404 refusal OK");

    // M10: Test wrong-password lockout (> 15 wrong guesses in 60s)
    const pwRoomRes = await fetch(`${BASE_HTTP}/v1/rooms`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        name: "Locked Vault",
        region: "enam",
        password: "actual-password",
      }),
    });
    assert.equal(pwRoomRes.status, 201);
    const pwRoom = await pwRoomRes.json();

    for (let i = 0; i < 15; i++) {
      const guesser = await TestClient.connect(pwRoom.ws_path);
      guesser.sendJson({ t: "hello", v: 2, nick: "Guesser", pw: `bad-${i}` });
      const ref = await guesser.nextJson("refused");
      assert.equal(ref.reason, "Wrong room password.");
      await guesser.waitClose();
    }
    const lockedOut = await TestClient.connect(pwRoom.ws_path);
    lockedOut.sendJson({ t: "hello", v: 2, nick: "Guesser", pw: "bad-15" });
    const lockoutRef = await lockedOut.nextJson("refused");
    assert.equal(
      lockoutRef.reason,
      "Too many failed password attempts. Try again shortly.",
    );
    await lockedOut.waitClose();
    console.log("[e2e] Wrong-password brute-force lockout OK");

    console.log("[e2e] ALL E2E CHECKS PASSED!");
  } catch (err) {
    console.error("[e2e] FAILED:", err);
    console.error("[e2e] Wrangler logs:\n" + wranglerLogs.join(""));
    process.exitCode = 1;
  } finally {
    try {
      process.kill(-proc.pid, "SIGTERM");
    } catch {
      try {
        proc.kill("SIGTERM");
      } catch {}
    }
    await sleep(400);
    if (proc.exitCode === null) {
      try {
        process.kill(-proc.pid, "SIGKILL");
      } catch {
        try {
          proc.kill("SIGKILL");
        } catch {}
      }
    }
    proc.stdout?.destroy();
    proc.stderr?.destroy();
  }
}

runTests();
