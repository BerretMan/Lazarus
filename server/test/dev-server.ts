// Relais local : `npm run dev -- [port] [fichier.db]` (base en mémoire par défaut).
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { DatabaseSync } from "node:sqlite";
import type { Duplex } from "node:stream";
import { handle, sha256, type Env } from "../src/index.ts";

export function fauxD1(fichier = ":memory:") {
  const db = new DatabaseSync(fichier);
  // Les tests ouvrent le même fichier : attendre son tour plutôt que répondre 500.
  db.exec("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000");
  db.exec(readFileSync(new URL("../schema.sql", import.meta.url), "utf8"));
  /** Taille de base annoncée, comme le fait D1. */
  const taille = { octets: 0 };
  const prepare = (sql: string) => ({
    bind: (...v: any[]) => ({
      first: async () => (db.prepare(sql).get(...v) as any) ?? null,
      all: async () => ({ results: db.prepare(sql).all(...v) as any[] }),
      run: async () => ({ meta: { changes: Number(db.prepare(sql).run(...v).changes), size_after: taille.octets } }),
      _run: () => db.prepare(sql).run(...v),
    }),
  });
  const batch = async (l: any[]) => {
    db.exec("BEGIN");
    try {
      l.forEach((s) => s._run());
      db.exec("COMMIT");
    } catch (e) {
      db.exec("ROLLBACK");
      throw e;
    }
  };
  return { db, taille, d1: { prepare, batch } as any };
}

export function demarrer(port: number, fichier?: string) {
  const { d1 } = fauxD1(fichier);
  const ecoutes = new Map<string, Set<Duplex>>();
  // Trame texte « ! » non masquée : le strict nécessaire du protocole WebSocket côté serveur.
  const env: Env = { DB: d1, SONNER: (c) => ecoutes.get(c)?.forEach((s) => s.write(Buffer.from([0x81, 1, 0x21]))) };
  // Pour les tests : le relais « tombe » après ce nombre de morceaux de fichier reçus ou rendus.
  let avantPanne = Number(process.env.LAZARUS_PANNE_APRES ?? Infinity);
  const s = createServer(async (req, res) => {
    const l: Buffer[] = [];
    for await (const c of req) l.push(c as Buffer);
    const body = l.length ? Buffer.concat(l) : undefined;
    const r = await handle(new Request(`http://localhost${req.url}`, { method: req.method, headers: req.headers as any, body }), env);
    if (req.method !== "DELETE" && req.url?.startsWith("/fichiers/") && --avantPanne < 0) process.exit(1);
    res.writeHead(r.status, Object.fromEntries(r.headers));
    res.end(await r.text());
  });
  s.on("upgrade", async (req, soc) => {
    soc.on("error", () => {});
    const j = req.headers.authorization?.replace("Bearer ", "") ?? "";
    const c = await d1.prepare("SELECT id FROM comptes WHERE jeton_hash=?").bind(await sha256(j)).first();
    if (!c || req.url !== "/reveil") return void soc.end("HTTP/1.1 401 Unauthorized\r\n\r\n");
    const cle = createHash("sha1").update(req.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
    soc.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${cle}\r\n\r\n`);
    if (!ecoutes.has(c.id)) ecoutes.set(c.id, new Set());
    ecoutes.get(c.id)!.add(soc);
    soc.on("close", () => ecoutes.get(c.id)?.delete(soc));
    soc.resume();
  });
  s.listen(port, "127.0.0.1", () => console.log(`relais sur http://127.0.0.1:${(s.address() as any).port}`));
  return s;
}

if (import.meta.main) demarrer(Number(process.argv[2] ?? 8788), process.argv[3]);
