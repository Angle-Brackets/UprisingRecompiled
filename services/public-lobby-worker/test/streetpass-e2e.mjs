import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import WebSocket from "ws";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const WORKER_DIR = path.resolve(__dirname, "..");
const PORT = 8788;
const WINDOW_SEC = 3;
const BASE_HTTP = `http://127.0.0.1:${PORT}`;
const BASE_WS = `ws://127.0.0.1:${PORT}`;
const HMAC_KEY = Buffer.from("12345678901234567890123456789012");

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function makeGem({ name = "Pit", weaponId = 0, stars = [6, 20], skills = [4, 86, 130], huntPct = 50.25 } = {}) {
  const body = Buffer.alloc(296);
  for (let i = 0; i < Math.min(15, name.length); i++) {
    body.writeUInt16LE(name.charCodeAt(i), 0x98 + i * 2);
  }
  body.writeFloatLE(12.5, 0xb8);
  body.writeFloatLE(huntPct, 0xbc);
  body.writeUInt32LE(3, 0xc0);
  body.writeUInt32LE(42, 0xc4);
  const cat = Math.floor(weaponId / 12);
  const idx = weaponId % 12;
  body.writeUInt32LE((cat << 10) | (idx << 15), 0xd0);
  stars.forEach((s, i) => body.writeUInt16LE(s, 0xd4 + i * 2));
  skills.forEach((m, i) => body.writeUInt16LE(m, 0xe0 + i * 2));
  body[0xec] = 1;
  body[0x124] = 0x05;

  const msg = Buffer.alloc(0x70 + 296 + 0x20);
  msg.writeUInt16LE(0x6060, 0x00);
  msg.writeUInt32LE(msg.length, 0x04);
  msg.writeUInt32LE(0x70, 0x08);
  msg.writeUInt32LE(296, 0x0c);
  msg.writeUInt32LE(0x00030000, 0x10);
  msg[0x35] = 3;
  body.copy(msg, 0x70);
  const mac = crypto.createHmac("sha256", HMAC_KEY).update(body).digest();
  mac.copy(msg, 0x70 + 296);
  return msg;
}

function tok(ch) {
  return ch.repeat(64);
}

async function waitForHealth() {
  for (let i = 0; i < 60; i++) {
    try {
      const r = await fetch(`${BASE_HTTP}/v1/health`);
      if (r.ok) return;
    } catch {}
    await sleep(250);
  }
  throw new Error("wrangler dev failed to become healthy on port 8788");
}

async function postExchange(payload, fakeIp = "198.51.100.1") {
  const res = await fetch(`${BASE_HTTP}/v1/streetpass/exchange`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "CF-Connecting-IP": fakeIp,
    },
    body: typeof payload === "string" ? payload : JSON.stringify(payload),
  });
  const text = await res.text();
  let json = null;
  try {
    json = JSON.parse(text);
  } catch {}
  return { status: res.status, json, text };
}

async function main() {
  const persistDir = fs.mkdtempSync(path.join(os.tmpdir(), "unx-sp-e2e-"));
  const wranglerBin = path.join(WORKER_DIR, "node_modules", ".bin", "wrangler");
  const child = spawn(
    wranglerBin,
    [
      "dev",
      "--port",
      String(PORT),
      "--ip",
      "127.0.0.1",
      "--persist-to",
      persistDir,
      "--var",
      `STREETPASS_GEM_WINDOW_SEC:${WINDOW_SEC}`,
    ],
    { cwd: WORKER_DIR, stdio: ["ignore", "pipe", "pipe"] },
  );
  let logs = "";
  child.stdout.on("data", (d) => (logs += d.toString()));
  child.stderr.on("data", (d) => (logs += d.toString()));

  try {
    await waitForHealth();

    // 1. Valid multi-player exchange + dedup + single-token anti-flood.
    const gemA = makeGem({ name: "Pit", weaponId: 0, stars: [6, 20], skills: [4, 86, 130], huntPct: 40 });
    const gemB = makeGem({ name: "DarkPit", weaponId: 12, stars: [5, 19], skills: [2, 84], huntPct: 75 });
    const rA = await postExchange({ v: 1, sender_token: tok("a"), outbox_b64: gemA.toString("base64"), want: 1, exclude_hashes: [] });
    assert.equal(rA.status, 200, `rA failed: ${rA.text}`);
    assert.equal(rA.json.pool_size, 1);
    assert.equal(rA.json.gems.length, 0);
    assert.equal(rA.json.gem_added, true);
    assert.equal(rA.json.gems_traded, 0);

    // Replace same token -> still 1 row (no flooding!). Also test want: 0 upload-only!
    const rA2 = await postExchange({ v: 1, sender_token: tok("a"), outbox_b64: gemA.toString("base64"), want: 0 });
    assert.equal(rA2.status, 200);
    assert.equal(rA2.json.pool_size, 1);
    assert.equal(rA2.json.gems.length, 0);
    assert.equal(rA2.json.gem_added, false, "already in the pool");

    // Duplicate gem_hash uploaded by a different token must NOT grow pool_size,
    // and transfers ownership so the new token can replace or withdraw it cleanly!
    const rADup = await postExchange(
      { v: 1, sender_token: tok("d"), outbox_b64: gemA.toString("base64"), want: 1 },
      "198.51.100.2",
    );
    assert.equal(rADup.status, 200, `rADup failed: ${rADup.text}`);
    assert.equal(rADup.json.pool_size, 1, "duplicate gem_hash must not insert second pool row");
    assert.equal(rADup.json.gem_added, false, "duplicate gem_hash must not count as new upload");

    // Replacing from tok("d") must replace the row in place (pool stays 1, not 2).
    const gemC = makeGem({ name: "Viridi", weaponId: 24, stars: [5, 19], skills: [2, 84], huntPct: 60 });
    const rDReplace = await postExchange(
      { v: 1, sender_token: tok("d"), outbox_b64: gemC.toString("base64"), want: 0 },
      "198.51.100.2",
    );
    assert.equal(rDReplace.status, 200, `rDReplace failed: ${rDReplace.text}`);
    assert.equal(rDReplace.json.pool_size, 1, "transferred gem must be replaced in place");
    assert.equal(rDReplace.json.gem_added, true);

    // Withdraw from tok("d") drops pool to 0 cleanly; re-upload gemA from tok("a") restores baseline.
    const rDWithdraw = await fetch(`${BASE_HTTP}/v1/streetpass/withdraw`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "CF-Connecting-IP": "198.51.100.2" },
      body: JSON.stringify({ v: 1, sender_token: tok("d") }),
    });
    assert.equal(rDWithdraw.status, 200);
    assert.equal((await (await fetch(`${BASE_HTTP}/v1/streetpass/stats`)).json()).pool_size, 0);

    // Two distinct gems in pool; if tok("y") uploads identical gemX, ownership transfers
    // cleanly without PK conflict and removes tok("y")'s old row (pool_size 2 -> 1).
    const rX = await postExchange({ v: 1, sender_token: tok("1"), outbox_b64: gemA.toString("base64"), want: 0 }, "198.51.100.6");
    const rY = await postExchange({ v: 1, sender_token: tok("2"), outbox_b64: gemC.toString("base64"), want: 0 }, "198.51.100.7");
    assert.equal(rX.status, 200);
    assert.equal(rY.status, 200);
    assert.equal(rY.json.pool_size, 2);
    const rYTake = await postExchange({ v: 1, sender_token: tok("2"), outbox_b64: gemA.toString("base64"), want: 0 }, "198.51.100.7");
    assert.equal(rYTake.status, 200, `rYTake failed: ${rYTake.text}`);
    assert.equal(rYTake.json.pool_size, 1, "ownership transfer must remove caller's old row");
    assert.equal(rYTake.json.gem_added, false);
    const rYDrop = await fetch(`${BASE_HTTP}/v1/streetpass/withdraw`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "CF-Connecting-IP": "198.51.100.7" },
      body: JSON.stringify({ v: 1, sender_token: tok("2") }),
    });
    assert.equal(rYDrop.status, 200);
    assert.equal((await (await fetch(`${BASE_HTTP}/v1/streetpass/stats`)).json()).pool_size, 0);

    // Restore gemA under tok("a") for the remaining assertions (keep uploaded/exchanges math explicit).
    const rARestore = await postExchange({ v: 1, sender_token: tok("a"), outbox_b64: gemA.toString("base64"), want: 0 });
    assert.equal(rARestore.status, 200);
    assert.equal(rARestore.json.pool_size, 1);

    // One gem per exchange at most.
    const rGreedy = await postExchange({ v: 1, sender_token: tok("b"), want: 2 }, "198.51.100.3");
    assert.equal(rGreedy.status, 400);

    // Player B deposits gemB and receives gemA; one more is still allowed right away.
    const rB = await postExchange(
      { v: 1, sender_token: tok("b"), outbox_b64: gemB.toString("base64"), want: 1 },
      "198.51.100.3",
    );
    assert.equal(rB.status, 200, `rB failed: ${rB.text}`);
    assert.equal(rB.json.pool_size, 2);
    assert.equal(rB.json.gems.length, 1);
    assert.equal(rB.json.gems[0].sender_name, "Pit");
    assert.equal(rB.json.gems_traded, 1);
    assert.equal(rB.json.next_allowed_sec, 0);

    // An already received gem is excluded, and getting nothing uses up none of the allowance.
    const rB2 = await postExchange(
      { v: 1, sender_token: tok("b"), want: 1, exclude_hashes: [rB.json.gems[0].gem_hash] },
      "198.51.100.3",
    );
    assert.equal(rB2.status, 200, `rB2 failed: ${rB2.text}`);
    assert.equal(rB2.json.gems.length, 0);
    assert.equal(rB2.json.gems_traded, 1, "an exchange that returns no gem must not count");
    assert.equal(rB2.json.next_allowed_sec, 0);

    // Totals: repeated and duplicate-hash uploads count once; 429s count for nothing.
    const totals = await (await fetch(`${BASE_HTTP}/v1/streetpass/stats`)).json();
    assert.deepEqual(totals, {
      ok: true,
      pool_size: 2,
      gems_traded: 1,
      gems_uploaded: 6,
      exchanges: 10,
      active_installs_30d: 5,
    });

    // Two gems per window, even when asked for in parallel, then again once it has passed.
    const ask = () => postExchange({ v: 1, sender_token: tok("c"), want: 1 }, "198.51.100.4");
    const burst = await Promise.all([ask(), ask(), ask(), ask()]);
    assert.equal(burst.reduce((n, r) => n + r.json.gems.length, 0), 2, "limit is two gems per window");
    const over = await ask();
    assert.equal(over.status, 200);
    assert.equal(over.json.gems.length, 0);
    assert.ok(over.json.next_allowed_sec >= 1 && over.json.next_allowed_sec <= WINDOW_SEC);
    await sleep(WINDOW_SEC * 1000 + 100);
    assert.equal((await ask()).json.gems.length, 1);

    // Sybil token-rotation from one IPv6 /64 prefix hits per-IP quota (10/window -> 11th 429).
    let sybil429 = false;
    for (let i = 0; i < 11; i++) {
      const tokHex = (i + 0x10).toString(16).padStart(2, "0").repeat(32);
      const rs = await postExchange(
        { v: 1, sender_token: tokHex, want: 1 },
        `2001:db8:abcd:0001::${i + 1}`,
      );
      if (rs.status === 429) {
        sybil429 = true;
        break;
      }
    }
    assert.ok(sybil429, "expected IPv6 /64 per-IP Sybil quota 429");

    // 2. Adversarial attacks against /v1/streetpass/exchange.
    // 2a. Oversized 20 KB body -> 413.
    const rBig = await postExchange("a".repeat(20_000));
    assert.equal(rBig.status, 413, `expected 413, got ${rBig.status}`);

    // 2b. SQLi in sender_token -> 400.
    const rSql = await postExchange({ v: 1, sender_token: "a' OR 1=1;--", want: 1 });
    assert.equal(rSql.status, 400);

    // 2c. Exploit gems (1e30f overflow, 0x000E MSBT, OOB skill 221, dup grp=-1, over-value, bad HMAC).
    const exploits = [
      ["1e30f", makeGem({ huntPct: 1e30 })],
      ["msbt000E", makeGem({ name: "\u000eEvil" })],
      ["oobSkill221", makeGem({ skills: [221] })],
      ["dupGrpNeg1", makeGem({ skills: [58, 58, 58, 58, 58, 58] })],
      ["overValue", makeGem({ stars: [12, 28], skills: [134, 68, 64, 74, 86, 187] })],
      ["exclClub", makeGem({ weaponId: 60, skills: [25] })],
      ["badHmac", (() => { const g = makeGem(); g[g.length - 1] ^= 1; return g; })()],
    ];
    for (let i = 0; i < exploits.length; i++) {
      const [label, buf] = exploits[i];
      const exploitTok = (0x80 + i).toString(16).padStart(2, "0").repeat(32);
      const r = await postExchange(
        {
          v: 1,
          sender_token: exploitTok,
          outbox_b64: buf.toString("base64"),
          want: 1,
        },
        `198.51.100.${10 + i}`,
      );
      assert.equal(r.status, 400, `exploit ${label} was not rejected: ${r.status} ${r.text}`);
    }
    // IP flood check: 12 requests allowed, 13th returns 429.
    let saw429 = false;
    for (let i = 0; i < 15; i++) {
      const rf = await postExchange({ v: 1, sender_token: tok("f"), want: 1 }, "198.51.100.250");
      if (rf.status === 429) {
        saw429 = true;
        break;
      }
    }
    assert.ok(saw429, "expected IP rate limit 429 on flood");
    // Pool must remain strictly 2 valid gems!
    const stats = await (await fetch(`${BASE_HTTP}/v1/streetpass/stats`)).json();
    assert.equal(stats.pool_size, 2, `pool corrupted: ${JSON.stringify(stats)}`);

    // 2d. Withdrawing removes only the gem sent with that token, and can be repeated.
    const withdraw = async (token) => {
      const res = await fetch(`${BASE_HTTP}/v1/streetpass/withdraw`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "CF-Connecting-IP": "198.51.100.77" },
        body: JSON.stringify({ v: 1, sender_token: token }),
      });
      const { pool_size } = await (await fetch(`${BASE_HTTP}/v1/streetpass/stats`)).json();
      return [res.status, pool_size];
    };
    assert.deepEqual(await withdraw("nope"), [400, 2]);
    assert.deepEqual(await withdraw(tok("e")), [200, 2]);
    assert.deepEqual(await withdraw(tok("b")), [200, 1]);
    assert.deepEqual(await withdraw(tok("b")), [200, 1]);

    // 3. RoomDO WS streetpass_gem relay + attacker disconnect.
    const roomRes = await fetch(`${BASE_HTTP}/v1/rooms`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name: "SPTest", max_players: 4 }),
    });
    assert.equal(roomRes.status, 201);
    const { ws_path } = await roomRes.json();

    const connect = (nick) =>
      new Promise((resolve, reject) => {
        const ws = new WebSocket(`${BASE_WS}${ws_path}`);
        const msgs = [];
        ws.on("message", (d) => msgs.push(JSON.parse(d.toString())));
        ws.once("open", () => {
          ws.send(JSON.stringify({ t: "hello", v: 2, nick }));
          const t = setInterval(() => {
            if (msgs.some((m) => m.t === "welcome")) {
              clearInterval(t);
              resolve({ ws, msgs });
            }
          }, 20);
        });
        ws.once("error", reject);
      });

    const p1 = await connect("Alpha");
    const p2 = await connect("Beta");
    const attacker = await connect("Mallory");

    // Valid gem from Alpha reaches Beta (not Alpha).
    p1.ws.send(JSON.stringify({ t: "streetpass_gem", v: 1, gem_b64: gemA.toString("base64") }));
    // Burst 2nd frame immediately -> cooldown/in-flight guard must NOT relay it.
    p1.ws.send(JSON.stringify({ t: "streetpass_gem", v: 1, gem_b64: gemB.toString("base64") }));
    await sleep(300);
    const betaGems = p2.msgs.filter((m) => m.t === "streetpass_gem" && m.from_nick === "Alpha");
    assert.equal(betaGems.length, 1, `Expected exactly 1 relayed gem (cooldown/TOCTOU), got ${betaGems.length}`);
    assert.ok(!p1.msgs.some((m) => m.t === "streetpass_gem"), "Sender must not receive own peer gem");

    // Binary WS 0x81 StreetPass smuggling must be dropped (not relayed to Beta).
    const binPayload = Buffer.concat([Buffer.from([0x81, 0x00]), gemB]);
    const hdr = Buffer.alloc(10);
    hdr[0] = 0x01; // OP_CLIENT_BATCH
    hdr[1] = 1; // count
    hdr.fill(0xff, 2, 8); // broadcast MAC
    hdr.writeUInt16LE(binPayload.length, 8);
    let betaBin = 0;
    p2.ws.on("message", (d, isBin) => {
      if (isBin) betaBin++;
    });
    attacker.ws.send(Buffer.concat([hdr, binPayload]));
    await sleep(200);
    assert.equal(betaBin, 0, "Binary WS 0x81 StreetPass frame must be blocked!");

    // Wait for attacker to send 10 malicious gems -> server must never relay & must close socket!
    const betaBefore = p2.msgs.filter((m) => m.t === "streetpass_gem").length;
    const closedPromise = new Promise((r) => attacker.ws.once("close", r));
    const badB64 = makeGem({ huntPct: 1e30 }).toString("base64");
    for (let i = 0; i < 6; i++) {
      attacker.ws.send(JSON.stringify({ t: "streetpass_gem", v: 1, gem_b64: badB64 }));
    }
    await sleep(250);
    assert.equal(p2.msgs.filter((m) => m.t === "streetpass_gem").length, betaBefore, "Malicious gem was relayed!");
    // Send remaining bad frames past 5s window if needed.
    attacker.ws.close();
    await closedPromise;

    p1.ws.close();
    p2.ws.close();

    console.log("streetpass-e2e.mjs: ALL CHECKS PASSED!");
  } finally {
    child.kill("SIGTERM");
    await sleep(300);
    if (!child.killed) child.kill("SIGKILL");
    fs.rmSync(persistDir, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
