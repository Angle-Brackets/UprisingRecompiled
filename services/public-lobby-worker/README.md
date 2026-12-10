# UprisingNX Public Lobby Worker

Cloudflare Worker + SQLite Durable Objects public lobby server (`uprising-lobby`) for UprisingNX multiplayer rooms (protocol v2).

## Architecture

- **`src/index.ts`**: HTTP router, CORS headers, ephemeral salted-hash rate limiter for `POST /v1/rooms`, region resolution, and WebSocket upgrade forwarding.
- **`src/directory.ts` (`DirectoryDO`)**: Singleton SQLite Durable Object storing active room summaries (no IP addresses or password hashes), sorted by `player_count DESC, created_at DESC`, with automatic 120s stale-room pruning.
- **`src/room.ts` (`RoomDO`)**: Per-room Durable Object using the Cloudflare WebSocket Hibernation API (`ctx.acceptWebSocket` + `serializeAttachment`) so idle rooms incur zero compute duration. Handles handshake auth, virtual MAC allocation (`02:5A:4B:00:00:01..06`), roster/playing/chat/ping messages, and batched `0x01` -> stamped `0x02` binary packet relay.
- **`src/protocol.ts`**: Protocol constants, region mapping, UTF-8/length sanitizers, salted SHA-256 password hashing with constant-time compare, and binary frame codecs.

## Local Development

```bash
npm install
npm run dev
```

## Verification

```bash
npm run typecheck
npm test
npm run test:e2e
```

## Deployment

Authenticate Wrangler in your shell (never commit tokens or `.dev.vars`), then deploy:

```bash
npx wrangler login
npm run deploy
```

`wrangler.toml` uses SQLite-backed Durable Objects (`new_sqlite_classes = ["DirectoryDO", "RoomDO"]`), which works on both the Cloudflare Workers Free and Paid plans.
