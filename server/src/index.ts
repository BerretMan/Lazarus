// Relais Lazarus (Cloudflare Worker + D1) : garde des enveloppes chiffrées jusqu'à leur réception.
// Les jetons sont stockés hachés. Rien ici ne permet de lire un message ni d'en connaître l'expéditeur déclaré.

export interface Env {
  DB: D1Like;
  /** Durable Object qui tient les WebSockets « nouveau message ». */
  REVEIL?: { idFromName(n: string): unknown; get(id: unknown): { fetch(r: Request): Promise<Response> } };
  /** Injectables en test. */
  SONNER?: (compte: string) => void;
  NOW?: () => number;
}

// Sous-ensemble de D1 utilisé ici (permet un faux D1 en test).
interface Requete {
  first<T = Record<string, unknown>>(): Promise<T | null>;
  all<T = Record<string, unknown>>(): Promise<{ results: T[] }>;
  run(): Promise<{ meta?: { changes?: number; size_after?: number } }>;
}
export interface D1Like {
  prepare(sql: string): { bind(...v: unknown[]): Requete };
  batch(l: unknown[]): Promise<unknown>;
}

const JOUR = 86_400_000;
const GARDE = 30 * JOUR;
const MAX_CORPS = 96 * 1024;
const MAX_REQUETE = 1024 * 1024;
const MAX_BOITE = 1000;
const MAX_UNIQUES = 100;
const LOT = 50;
/** Morceau de fichier en base64 : 720 Kio une fois décodé. D1 refuse une valeur de plus de 2 Mo. */
const MAX_MORCEAU = 983_040;
/** Un fichier de 25 Mio complété, plus son sceau, tient en 36 morceaux. */
const MAX_MORCEAUX = 36;
/** Par destinataire, en base64. */
const MAX_FICHIERS = 128 * 1024 * 1024;
/** Une base D1 gratuite s'arrête à 500 Mo : au-delà de ce seuil, plus de fichiers, pour que les messages passent encore. */
const MAX_BASE = 400_000_000;
/** Un petit morceau compte au moins pour ceci : le quota borne ainsi aussi le nombre de lignes. */
const MIN_COMPTE = 16 * 1024;

const json = (corps: unknown, status = 200) =>
  new Response(JSON.stringify(corps), { status, headers: { "content-type": "application/json", "cache-control": "no-store" } });
const err = (status: number, erreur: string) => json({ erreur }, status);
class Refus extends Error {
  status: number;
  constructor(status: number, m: string) {
    super(m);
    this.status = status;
  }
}

const hex = (b: Uint8Array) => [...b].map((x) => x.toString(16).padStart(2, "0")).join("");
export const sha256 = async (s: string) => hex(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s))));

const estSecret = (v: unknown): v is string => typeof v === "string" && /^[0-9a-f]{64}$/.test(v);
const estId = (v: unknown): v is string => typeof v === "string" && /^[0-9a-f]{32}$/.test(v);
const estB64 = (v: unknown, max: number): v is string => typeof v === "string" && v.length > 0 && v.length <= max && /^[A-Za-z0-9+/]+={0,2}$/.test(v);
const estNum = (v: unknown, max: number): v is number => Number.isInteger(v) && (v as number) >= 0 && (v as number) <= max;

/** Clé publique, signée ou non, réduite aux champs attendus. */
function cle(v: any, signee: boolean): { id: number; cle: string; sig?: string } {
  if (!v || !estNum(v.id, 0xffffff) || !estB64(v.cle, 4096) || (signee && !estB64(v.sig, 128))) throw new Refus(400, "clé invalide");
  return signee ? { id: v.id, cle: v.cle, sig: v.sig } : { id: v.id, cle: v.cle };
}
function liste(v: any, signee: boolean) {
  if (v === undefined) return [];
  if (!Array.isArray(v) || v.length > MAX_UNIQUES) throw new Refus(400, "liste de clés invalide");
  return v.map((x) => cle(x, signee));
}

async function corps(req: Request): Promise<any> {
  if (Number(req.headers.get("content-length") ?? 0) > MAX_REQUETE) throw new Refus(413, "trop gros");
  const t = await req.text();
  if (t.length > MAX_REQUETE) throw new Refus(413, "trop gros");
  try {
    const v = JSON.parse(t);
    if (v && typeof v === "object") return v;
  } catch {}
  throw new Refus(400, "JSON attendu");
}

/** Un abonné IPv6 dispose d'un /64 entier : le compter adresse par adresse ne limiterait rien. */
export function origine(ip: string): string {
  if (!ip.includes(":") || ip.includes(".")) return ip;
  const [debut, fin] = ip.toLowerCase().split("::");
  const g = debut ? debut.split(":") : [];
  if (fin !== undefined) {
    const f = fin ? fin.split(":") : [];
    g.push(...Array(Math.max(0, 8 - g.length - f.length)).fill("0"), ...f);
  }
  return g.slice(0, 4).map((x) => x.replace(/^0+(?=.)/, "")).join(":");
}

/** Compteur à fenêtre fixe. L'adresse IP n'est gardée que hachée, et le temps de la fenêtre. */
async function limiter(env: Env, req: Request, quoi: string, max: number, duree: number, now: number) {
  const ip = origine(req.headers.get("cf-connecting-ip") ?? "local");
  const fenetre = Math.floor(now / duree);
  const k = await sha256(`${quoi}|${fenetre}|${ip}`);
  const r = await env.DB.prepare("INSERT INTO debits(cle,n,fin) VALUES(?,1,?) ON CONFLICT(cle) DO UPDATE SET n=n+1 RETURNING n")
    .bind(k, (fenetre + 1) * duree)
    .first<{ n: number }>();
  if ((r?.n ?? 0) > max) throw new Refus(429, "trop de requêtes, réessayez plus tard");
}

async function proprietaire(env: Env, req: Request): Promise<string> {
  const j = /^Bearer ([0-9a-f]{64})$/.exec(req.headers.get("authorization") ?? "")?.[1];
  const c = j && (await env.DB.prepare("SELECT id FROM comptes WHERE jeton_hash=?").bind(await sha256(j)).first<{ id: string }>());
  if (!c) throw new Refus(401, "jeton refusé");
  return c.id;
}

/** Vérifie le jeton de dépôt. Même réponse pour un compte absent : on ne peut pas sonder les identifiants. */
async function depot(env: Env, req: Request, id: string) {
  const j = req.headers.get("x-depot");
  const c = estId(id) && estSecret(j) && (await env.DB.prepare("SELECT * FROM comptes WHERE id=? AND depot_hash=?").bind(id, await sha256(j)).first<any>());
  if (!c) throw new Refus(403, "dépôt refusé");
  return c;
}

function inserer(env: Env, compte: string, genre: "ec" | "kyber", l: { id: number }[]) {
  return l.map((c) => env.DB.prepare("INSERT OR REPLACE INTO cles_uniques(compte,genre,id,cle) VALUES(?,?,?,?)").bind(compte, genre, c.id, JSON.stringify(c)));
}

async function compter(env: Env, compte: string) {
  const r = await env.DB.prepare("SELECT genre, count(*) AS n FROM cles_uniques WHERE compte=? GROUP BY genre").bind(compte).all<{ genre: string; n: number }>();
  const n = (g: string) => r.results.find((x) => x.genre === g)?.n ?? 0;
  return { ec: n("ec"), kyber: n("kyber") };
}

async function sonner(env: Env, compte: string) {
  env.SONNER?.(compte);
  // Un réveil perdu n'est pas grave : le client relève aussi sa boîte régulièrement.
  if (env.REVEIL) await env.REVEIL.get(env.REVEIL.idFromName(compte)).fetch(new Request("https://reveil/sonner", { method: "POST" })).catch(() => {});
}

async function route(req: Request, env: Env): Promise<Response> {
  const now = env.NOW?.() ?? Date.now();
  const url = new URL(req.url);
  const [, a = "", b = "", reste] = url.pathname.split("/");
  if (reste !== undefined) return err(404, "inconnu");
  const op = `${req.method} /${a}${b ? "/:x" : ""}`;
  switch (op) {
    case "GET /":
      return json({ service: "lazarus-relais", version: 1 });

    case "POST /comptes": {
      await limiter(env, req, "comptes", 10, 3_600_000, now);
      const v = await corps(req);
      if (!estSecret(v.jeton) || !estSecret(v.depot) || v.jeton === v.depot) return err(400, "jetons invalides");
      if (!estB64(v.identite, 64) || !estNum(v.enregistrement, 0x3fff)) return err(400, "identité invalide");
      const [signee, kyber, ec, kybers] = [cle(v.signee, true), cle(v.kyber, true), liste(v.uniques, false), liste(v.kyber_uniques, true)];
      const id = hex(crypto.getRandomValues(new Uint8Array(16)));
      await env.DB.batch([
        env.DB.prepare("INSERT INTO comptes(id,jeton_hash,depot_hash,identite,enregistrement,signee,kyber) VALUES(?,?,?,?,?,?,?)").bind(
          id, await sha256(v.jeton), await sha256(v.depot), v.identite, v.enregistrement, JSON.stringify(signee), JSON.stringify(kyber)),
        ...inserer(env, id, "ec", ec),
        ...inserer(env, id, "kyber", kybers),
      ]);
      return json({ id }, 201);
    }

    case "DELETE /comptes": {
      const id = await proprietaire(env, req);
      await env.DB.batch(["messages", "fichiers", "cles_uniques"].map((t) => env.DB.prepare(`DELETE FROM ${t} WHERE compte=?`).bind(id))
        .concat(env.DB.prepare("DELETE FROM comptes WHERE id=?").bind(id)));
      return json({});
    }

    case "GET /cles":
      return json(await compter(env, await proprietaire(env, req)));

    case "PUT /cles": {
      const id = await proprietaire(env, req);
      const v = await corps(req);
      const [ec, kybers] = [liste(v.uniques, false), liste(v.kyber_uniques, true)];
      const la = await compter(env, id);
      if (la.ec + ec.length > 2 * MAX_UNIQUES || la.kyber + kybers.length > 2 * MAX_UNIQUES) return err(409, "réserve de clés pleine");
      const l = [...inserer(env, id, "ec", ec), ...inserer(env, id, "kyber", kybers)];
      if (v.signee !== undefined) l.push(env.DB.prepare("UPDATE comptes SET signee=? WHERE id=?").bind(JSON.stringify(cle(v.signee, true)), id));
      if (v.kyber !== undefined) l.push(env.DB.prepare("UPDATE comptes SET kyber=? WHERE id=?").bind(JSON.stringify(cle(v.kyber, true)), id));
      if (l.length) await env.DB.batch(l);
      return json(await compter(env, id));
    }

    // POST et non GET : chaque appel consomme une clé à usage unique.
    case "POST /cles/:x": {
      await limiter(env, req, "cles", 30, 60_000, now);
      const c = await depot(env, req, b);
      const prendre = async (genre: string) => {
        // Une seule requête : deux appels simultanés n'obtiennent jamais la même clé.
        const r = await env.DB.prepare(
          "DELETE FROM cles_uniques WHERE compte=?1 AND genre=?2 AND id=(SELECT min(id) FROM cles_uniques WHERE compte=?1 AND genre=?2) RETURNING cle",
        ).bind(b, genre).first<{ cle: string }>();
        return r && JSON.parse(r.cle);
      };
      return json({
        identite: c.identite,
        enregistrement: c.enregistrement,
        signee: JSON.parse(c.signee),
        unique: await prendre("ec"),
        kyber: (await prendre("kyber")) ?? JSON.parse(c.kyber),
      });
    }

    case "POST /boite/:x": {
      await limiter(env, req, "boite", 120, 60_000, now);
      await depot(env, req, b);
      const v = await corps(req);
      if (!estId(v.id)) return err(400, "identifiant invalide");
      if (!estB64(v.corps, MAX_CORPS)) return err(413, "enveloppe invalide ou trop grosse");
      const n = await env.DB.prepare("SELECT count(*) AS n FROM messages WHERE compte=?").bind(b).first<{ n: number }>();
      if ((n?.n ?? 0) >= MAX_BOITE) return err(507, "boîte pleine");
      await env.DB.prepare("INSERT OR IGNORE INTO messages(compte,id,corps,recu) VALUES(?,?,?,?)").bind(b, v.id, v.corps, now).run();
      await sonner(env, b);
      return json({}, 201);
    }

    case "GET /boite": {
      const id = await proprietaire(env, req);
      const r = await env.DB.prepare("SELECT id,corps,recu FROM messages WHERE compte=? AND recu>? ORDER BY n LIMIT ?").bind(id, now - GARDE, LOT).all();
      return json({ messages: r.results });
    }

    case "DELETE /boite/:x": {
      const id = await proprietaire(env, req);
      await env.DB.prepare("DELETE FROM messages WHERE compte=? AND id=?").bind(id, b).run();
      return json({});
    }

    case "POST /fichiers/:x": {
      await limiter(env, req, "fichiers", 240, 60_000, now);
      await depot(env, req, b);
      const v = await corps(req);
      if (!estId(v.id) || !estNum(v.n, MAX_MORCEAUX - 1)) return err(400, "morceau invalide");
      if (!estB64(v.corps, MAX_MORCEAU)) return err(413, "morceau invalide ou trop gros");
      const taille = Math.max(v.corps.length, MIN_COMPTE);
      // Quota et dépôt en une seule requête : des envois simultanés ne peuvent pas le dépasser.
      const r = await env.DB.prepare(
        `INSERT OR IGNORE INTO fichiers(compte,id,n,corps,taille,recu) SELECT ?1,?2,?3,?4,?5,?6
         WHERE (SELECT coalesce(sum(taille),0) FROM fichiers WHERE compte=?1)+?5<=?7`,
      ).bind(b, v.id, v.n, v.corps, taille, now, MAX_FICHIERS).run();
      if (r.meta?.changes) {
        if ((r.meta.size_after ?? 0) <= MAX_BASE) return json({}, 201);
        await env.DB.prepare("DELETE FROM fichiers WHERE compte=? AND id=? AND n=?").bind(b, v.id, v.n).run();
        return err(507, "relais plein");
      }
      // Rien d'écrit : morceau déjà là (reprise après coupure), ou plus de place.
      const la = await env.DB.prepare("SELECT 1 AS la FROM fichiers WHERE compte=? AND id=? AND n=?").bind(b, v.id, v.n).first();
      return la ? json({}, 201) : err(507, "plus de place pour les fichiers");
    }

    case "GET /fichiers/:x": {
      const id = await proprietaire(env, req);
      const n = /^\d{1,2}$/.exec(url.searchParams.get("n") ?? "")?.[0];
      const r = n && (await env.DB.prepare("SELECT corps FROM fichiers WHERE compte=? AND id=? AND n=? AND recu>?").bind(id, b, Number(n), now - GARDE).first());
      return r ? json(r) : err(404, "morceau absent");
    }

    case "DELETE /fichiers/:x": {
      // Avec un jeton de dépôt : l'expéditeur reprend un fichier dont il est seul, avec le destinataire, à savoir le nom.
      if (req.headers.has("x-depot")) {
        await limiter(env, req, "fichiers", 240, 60_000, now);
        await depot(env, req, b);
        const f = url.searchParams.get("id");
        if (!estId(f)) return err(400, "identifiant invalide");
        await env.DB.prepare("DELETE FROM fichiers WHERE compte=? AND id=?").bind(b, f).run();
        return json({});
      }
      const id = await proprietaire(env, req);
      await env.DB.prepare("DELETE FROM fichiers WHERE compte=? AND id=?").bind(id, b).run();
      return json({});
    }

    case "GET /reveil": {
      const id = await proprietaire(env, req);
      if (!env.REVEIL || req.headers.get("upgrade")?.toLowerCase() !== "websocket") return err(426, "WebSocket attendue");
      return env.REVEIL.get(env.REVEIL.idFromName(id)).fetch(new Request("https://reveil/ecouter", { headers: { upgrade: "websocket" } }));
    }
  }
  return err(404, "inconnu");
}

export async function handle(req: Request, env: Env): Promise<Response> {
  try {
    return await route(req, env);
  } catch (e) {
    if (e instanceof Refus) return err(e.status, e.message);
    return err(500, "erreur interne"); // sans détail : rien à journaliser ni à révéler
  }
}

export async function purger(env: Env) {
  const now = env.NOW?.() ?? Date.now();
  await env.DB.batch([
    env.DB.prepare("DELETE FROM messages WHERE recu<=?").bind(now - GARDE),
    env.DB.prepare("DELETE FROM fichiers WHERE recu<=?").bind(now - GARDE),
    env.DB.prepare("DELETE FROM debits WHERE fin<=?").bind(now),
  ]);
}

/** Un par compte. L'API « hibernation » évite de payer le temps où la WebSocket est silencieuse. */
export class Reveil {
  ctx: any;
  constructor(ctx: any) {
    this.ctx = ctx;
    const Paire = (globalThis as any).WebSocketRequestResponsePair;
    if (Paire) ctx.setWebSocketAutoResponse(new Paire("ping", "pong"));
  }
  async fetch(req: Request): Promise<Response> {
    if (new URL(req.url).pathname === "/sonner") {
      for (const ws of this.ctx.getWebSockets()) try { ws.send("!"); } catch {}
      return new Response();
    }
    const [client, serveur] = Object.values(new (globalThis as any).WebSocketPair()) as any[];
    this.ctx.acceptWebSocket(serveur);
    return new Response(null, { status: 101, webSocket: client } as any);
  }
  webSocketMessage() {}
  webSocketClose(ws: any) {
    try { ws.close(); } catch {}
  }
}

export default {
  fetch: handle,
  scheduled: (_: unknown, env: Env) => purger(env),
};
