// Lazarus relay (Cloudflare Worker + D1): keeps encrypted envelopes until they are received. Tokens are
// stored hashed. Nothing here makes it possible to read a message or to know its declared sender.

export interface Env {
  DB: D1Like;
  /** Durable Object that holds the “new message” WebSockets. */
  REVEIL?: { idFromName(n: string): unknown; get(id: unknown): { fetch(r: Request): Promise<Response> } };
  /** Can be injected in tests. */
  RING?: (account: string) => void;
  NOW?: () => number;
}

// Subset of D1 used here (allows a fake D1 in tests).
interface Query {
  first<T = Record<string, unknown>>(): Promise<T | null>;
  all<T = Record<string, unknown>>(): Promise<{ results: T[] }>;
  run(): Promise<{ meta?: { changes?: number; size_after?: number } }>;
}
export interface D1Like {
  prepare(sql: string): { bind(...v: unknown[]): Query };
  batch(l: unknown[]): Promise<unknown>;
}

const DAY = 86_400_000;
const KEPT = 30 * DAY;
const MAX_BODY = 96 * 1024;
const MAX_REQUEST = 1024 * 1024;
const MAX_MAILBOX = 1000;
const MAX_ONE_TIME = 100;
const BATCH = 50;
/** File chunk in base64: 720 KiB once decoded. D1 refuses a value of more than 2 MB. */
const MAX_CHUNK = 983_040;
/** A 25 MiB file once padded, plus its seal, fits in 36 chunks. */
const MAX_CHUNKS = 36;
/** Per recipient, in base64. */
const MAX_FILES = 128 * 1024 * 1024;
/**
 * A free D1 database stops at 500 MB: beyond this threshold, no more files, so that messages still get
 * through.
 */
const MAX_DATABASE = 400_000_000;
/** A small chunk counts for at least this much: this way the quota also bounds the number of rows. */
const MIN_COUNTED = 16 * 1024;

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", "cache-control": "no-store" } });
const err = (status: number, message: string) => json({ erreur: message }, status);
class Refusal extends Error {
  status: number;
  constructor(status: number, m: string) {
    super(m);
    this.status = status;
  }
}

const hex = (b: Uint8Array) => [...b].map((x) => x.toString(16).padStart(2, "0")).join("");
export const sha256 = async (s: string) => hex(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s))));

const isSecret = (v: unknown): v is string => typeof v === "string" && /^[0-9a-f]{64}$/.test(v);
const isId = (v: unknown): v is string => typeof v === "string" && /^[0-9a-f]{32}$/.test(v);
const isB64 = (v: unknown, max: number): v is string => typeof v === "string" && v.length > 0 && v.length <= max && /^[A-Za-z0-9+/]+={0,2}$/.test(v);
const isNum = (v: unknown, max: number): v is number => Number.isInteger(v) && (v as number) >= 0 && (v as number) <= max;

/** Public key, signed or not, reduced to the expected fields. */
function key(v: any, signed: boolean): { id: number; cle: string; sig?: string } {
  if (!v || !isNum(v.id, 0xffffff) || !isB64(v.cle, 4096) || (signed && !isB64(v.sig, 128))) throw new Refusal(400, "invalid key");
  return signed ? { id: v.id, cle: v.cle, sig: v.sig } : { id: v.id, cle: v.cle };
}
function keyList(v: any, signed: boolean) {
  if (v === undefined) return [];
  if (!Array.isArray(v) || v.length > MAX_ONE_TIME) throw new Refusal(400, "invalid key list");
  return v.map((x) => key(x, signed));
}

async function readBody(req: Request): Promise<any> {
  if (Number(req.headers.get("content-length") ?? 0) > MAX_REQUEST) throw new Refusal(413, "too big");
  const t = await req.text();
  if (t.length > MAX_REQUEST) throw new Refusal(413, "too big");
  try {
    const v = JSON.parse(t);
    if (v && typeof v === "object") return v;
  } catch {}
  throw new Refusal(400, "JSON expected");
}

/** An IPv6 subscriber has a whole /64: counting it address by address would limit nothing. */
export function origin(ip: string): string {
  if (!ip.includes(":") || ip.includes(".")) return ip;
  const [head, tail] = ip.toLowerCase().split("::");
  const g = head ? head.split(":") : [];
  if (tail !== undefined) {
    const f = tail ? tail.split(":") : [];
    g.push(...Array(Math.max(0, 8 - g.length - f.length)).fill("0"), ...f);
  }
  return g.slice(0, 4).map((x) => x.replace(/^0+(?=.)/, "")).join(":");
}

/** Fixed-window counter. The IP address is only kept hashed, and for the time of the window. */
async function limit(env: Env, req: Request, what: string, max: number, duration: number, now: number) {
  const ip = origin(req.headers.get("cf-connecting-ip") ?? "local");
  const slot = Math.floor(now / duration);
  const k = await sha256(`${what}|${slot}|${ip}`);
  const r = await env.DB.prepare("INSERT INTO debits(cle,n,fin) VALUES(?,1,?) ON CONFLICT(cle) DO UPDATE SET n=n+1 RETURNING n")
    .bind(k, (slot + 1) * duration)
    .first<{ n: number }>();
  if ((r?.n ?? 0) > max) throw new Refusal(429, "too many requests, try again later");
}

async function owner(env: Env, req: Request): Promise<string> {
  const j = /^Bearer ([0-9a-f]{64})$/.exec(req.headers.get("authorization") ?? "")?.[1];
  const c = j && (await env.DB.prepare("SELECT id FROM comptes WHERE jeton_hash=?").bind(await sha256(j)).first<{ id: string }>());
  if (!c) throw new Refusal(401, "token refused");
  return c.id;
}

/** Checks the drop token. Same answer for a missing account: identifiers can't be probed. */
async function checkDrop(env: Env, req: Request, id: string) {
  const j = req.headers.get("x-depot");
  const c = isId(id) && isSecret(j) && (await env.DB.prepare("SELECT * FROM comptes WHERE id=? AND depot_hash=?").bind(id, await sha256(j)).first<any>());
  if (!c) throw new Refusal(403, "drop refused");
  return c;
}

function insertKeys(env: Env, account: string, kind: "ec" | "kyber", l: { id: number }[]) {
  return l.map((c) => env.DB.prepare("INSERT OR REPLACE INTO cles_uniques(compte,genre,id,cle) VALUES(?,?,?,?)").bind(account, kind, c.id, JSON.stringify(c)));
}

async function countKeys(env: Env, account: string) {
  const r = await env.DB.prepare("SELECT genre, count(*) AS n FROM cles_uniques WHERE compte=? GROUP BY genre").bind(account).all<{ genre: string; n: number }>();
  const n = (g: string) => r.results.find((x) => x.genre === g)?.n ?? 0;
  return { ec: n("ec"), kyber: n("kyber") };
}

async function ring(env: Env, account: string) {
  env.RING?.(account);
  // A lost wake-up isn't serious: the client also polls its mailbox regularly.
  if (env.REVEIL) await env.REVEIL.get(env.REVEIL.idFromName(account)).fetch(new Request("https://reveil/sonner", { method: "POST" })).catch(() => {});
}

async function route(req: Request, env: Env): Promise<Response> {
  const now = env.NOW?.() ?? Date.now();
  const url = new URL(req.url);
  const [, a = "", b = "", rest] = url.pathname.split("/");
  if (rest !== undefined) return err(404, "unknown");
  const op = `${req.method} /${a}${b ? "/:x" : ""}`;
  switch (op) {
    case "GET /":
      return json({ service: "lazarus-relais", version: 1 });

    case "POST /comptes": {
      await limit(env, req, "comptes", 10, 3_600_000, now);
      const v = await readBody(req);
      if (!isSecret(v.jeton) || !isSecret(v.depot) || v.jeton === v.depot) return err(400, "invalid tokens");
      if (!isB64(v.identite, 64) || !isNum(v.enregistrement, 0x3fff)) return err(400, "invalid identity");
      const [signed, kyber, ec, kybers] = [key(v.signee, true), key(v.kyber, true), keyList(v.uniques, false), keyList(v.kyber_uniques, true)];
      const id = hex(crypto.getRandomValues(new Uint8Array(16)));
      await env.DB.batch([
        env.DB.prepare("INSERT INTO comptes(id,jeton_hash,depot_hash,identite,enregistrement,signee,kyber) VALUES(?,?,?,?,?,?,?)").bind(
          id, await sha256(v.jeton), await sha256(v.depot), v.identite, v.enregistrement, JSON.stringify(signed), JSON.stringify(kyber)),
        ...insertKeys(env, id, "ec", ec),
        ...insertKeys(env, id, "kyber", kybers),
      ]);
      return json({ id }, 201);
    }

    case "DELETE /comptes": {
      const id = await owner(env, req);
      await env.DB.batch(["messages", "fichiers", "cles_uniques"].map((t) => env.DB.prepare(`DELETE FROM ${t} WHERE compte=?`).bind(id))
        .concat(env.DB.prepare("DELETE FROM comptes WHERE id=?").bind(id)));
      return json({});
    }

    case "GET /cles":
      return json(await countKeys(env, await owner(env, req)));

    case "PUT /cles": {
      const id = await owner(env, req);
      const v = await readBody(req);
      const [ec, kybers] = [keyList(v.uniques, false), keyList(v.kyber_uniques, true)];
      const existing = await countKeys(env, id);
      if (existing.ec + ec.length > 2 * MAX_ONE_TIME || existing.kyber + kybers.length > 2 * MAX_ONE_TIME) return err(409, "key store full");
      const l = [...insertKeys(env, id, "ec", ec), ...insertKeys(env, id, "kyber", kybers)];
      if (v.signee !== undefined) l.push(env.DB.prepare("UPDATE comptes SET signee=? WHERE id=?").bind(JSON.stringify(key(v.signee, true)), id));
      if (v.kyber !== undefined) l.push(env.DB.prepare("UPDATE comptes SET kyber=? WHERE id=?").bind(JSON.stringify(key(v.kyber, true)), id));
      if (l.length) await env.DB.batch(l);
      return json(await countKeys(env, id));
    }

    // POST and not GET: each call uses up a one-time key.
    case "POST /cles/:x": {
      await limit(env, req, "cles", 30, 60_000, now);
      const c = await checkDrop(env, req, b);
      const take = async (kind: string) => {
        // A single query: two simultaneous calls never get the same key.
        const r = await env.DB.prepare(
          "DELETE FROM cles_uniques WHERE compte=?1 AND genre=?2 AND id=(SELECT min(id) FROM cles_uniques WHERE compte=?1 AND genre=?2) RETURNING cle",
        ).bind(b, kind).first<{ cle: string }>();
        return r && JSON.parse(r.cle);
      };
      return json({
        identite: c.identite,
        enregistrement: c.enregistrement,
        signee: JSON.parse(c.signee),
        unique: await take("ec"),
        kyber: (await take("kyber")) ?? JSON.parse(c.kyber),
      });
    }

    case "POST /boite/:x": {
      await limit(env, req, "boite", 120, 60_000, now);
      await checkDrop(env, req, b);
      const v = await readBody(req);
      if (!isId(v.id)) return err(400, "invalid identifier");
      if (!isB64(v.corps, MAX_BODY)) return err(413, "envelope invalid or too big");
      const n = await env.DB.prepare("SELECT count(*) AS n FROM messages WHERE compte=?").bind(b).first<{ n: number }>();
      if ((n?.n ?? 0) >= MAX_MAILBOX) return err(507, "mailbox full");
      await env.DB.prepare("INSERT OR IGNORE INTO messages(compte,id,corps,recu) VALUES(?,?,?,?)").bind(b, v.id, v.corps, now).run();
      await ring(env, b);
      return json({}, 201);
    }

    case "GET /boite": {
      const id = await owner(env, req);
      const r = await env.DB.prepare("SELECT id,corps,recu FROM messages WHERE compte=? AND recu>? ORDER BY n LIMIT ?").bind(id, now - KEPT, BATCH).all();
      return json({ messages: r.results });
    }

    case "DELETE /boite/:x": {
      const id = await owner(env, req);
      await env.DB.prepare("DELETE FROM messages WHERE compte=? AND id=?").bind(id, b).run();
      return json({});
    }

    case "POST /fichiers/:x": {
      await limit(env, req, "fichiers", 240, 60_000, now);
      await checkDrop(env, req, b);
      const v = await readBody(req);
      if (!isId(v.id) || !isNum(v.n, MAX_CHUNKS - 1)) return err(400, "invalid chunk");
      if (!isB64(v.corps, MAX_CHUNK)) return err(413, "chunk invalid or too big");
      const size = Math.max(v.corps.length, MIN_COUNTED);
      // Quota and drop in a single query: simultaneous sendings can't exceed it.
      const r = await env.DB.prepare(
        `INSERT OR IGNORE INTO fichiers(compte,id,n,corps,taille,recu) SELECT ?1,?2,?3,?4,?5,?6
         WHERE (SELECT coalesce(sum(taille),0) FROM fichiers WHERE compte=?1)+?5<=?7`,
      ).bind(b, v.id, v.n, v.corps, size, now, MAX_FILES).run();
      if (r.meta?.changes) {
        if ((r.meta.size_after ?? 0) <= MAX_DATABASE) return json({}, 201);
        await env.DB.prepare("DELETE FROM fichiers WHERE compte=? AND id=? AND n=?").bind(b, v.id, v.n).run();
        return err(507, "relay full");
      }
      // Nothing written: chunk already there (resuming after a cutoff), or no room left.
      const existing = await env.DB.prepare("SELECT 1 AS la FROM fichiers WHERE compte=? AND id=? AND n=?").bind(b, v.id, v.n).first();
      return existing ? json({}, 201) : err(507, "no room left for files");
    }

    case "GET /fichiers/:x": {
      const id = await owner(env, req);
      const n = /^\d{1,2}$/.exec(url.searchParams.get("n") ?? "")?.[0];
      const r = n && (await env.DB.prepare("SELECT corps FROM fichiers WHERE compte=? AND id=? AND n=? AND recu>?").bind(id, b, Number(n), now - KEPT).first());
      return r ? json(r) : err(404, "chunk missing");
    }

    case "DELETE /fichiers/:x": {
      // With a drop token: the sender takes back a file whose name only they and the recipient know.
      if (req.headers.has("x-depot")) {
        await limit(env, req, "fichiers", 240, 60_000, now);
        await checkDrop(env, req, b);
        const f = url.searchParams.get("id");
        if (!isId(f)) return err(400, "invalid identifier");
        await env.DB.prepare("DELETE FROM fichiers WHERE compte=? AND id=?").bind(b, f).run();
        return json({});
      }
      const id = await owner(env, req);
      await env.DB.prepare("DELETE FROM fichiers WHERE compte=? AND id=?").bind(id, b).run();
      return json({});
    }

    case "GET /reveil": {
      const id = await owner(env, req);
      if (!env.REVEIL || req.headers.get("upgrade")?.toLowerCase() !== "websocket") return err(426, "WebSocket expected");
      return env.REVEIL.get(env.REVEIL.idFromName(id)).fetch(new Request("https://reveil/ecouter", { headers: { upgrade: "websocket" } }));
    }
  }
  return err(404, "unknown");
}

export async function handle(req: Request, env: Env): Promise<Response> {
  try {
    return await route(req, env);
  } catch (e) {
    if (e instanceof Refusal) return err(e.status, e.message);
    return err(500, "internal error"); // without detail: nothing to log or to reveal
  }
}

export async function purge(env: Env) {
  const now = env.NOW?.() ?? Date.now();
  await env.DB.batch([
    env.DB.prepare("DELETE FROM messages WHERE recu<=?").bind(now - KEPT),
    env.DB.prepare("DELETE FROM fichiers WHERE recu<=?").bind(now - KEPT),
    env.DB.prepare("DELETE FROM debits WHERE fin<=?").bind(now),
  ]);
}

/** One per account. The “hibernation” API avoids paying for the time the WebSocket is silent. */
export class Reveil {
  ctx: any;
  constructor(ctx: any) {
    this.ctx = ctx;
    const Pair = (globalThis as any).WebSocketRequestResponsePair;
    if (Pair) ctx.setWebSocketAutoResponse(new Pair("ping", "pong"));
  }
  async fetch(req: Request): Promise<Response> {
    if (new URL(req.url).pathname === "/sonner") {
      for (const ws of this.ctx.getWebSockets()) try { ws.send("!"); } catch {}
      return new Response();
    }
    const [client, server] = Object.values(new (globalThis as any).WebSocketPair()) as any[];
    this.ctx.acceptWebSocket(server);
    return new Response(null, { status: 101, webSocket: client } as any);
  }
  webSocketMessage() {}
  webSocketClose(ws: any) {
    try { ws.close(); } catch {}
  }
}

export default {
  fetch: handle,
  scheduled: (_: unknown, env: Env) => purge(env),
};
