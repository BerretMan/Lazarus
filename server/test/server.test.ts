import assert from "node:assert/strict";
import { test } from "node:test";
import { handle, origine, purger, type Env } from "../src/index.ts";
import { fauxD1 } from "./dev-server.ts";

const s = (c: string) => c.repeat(64);
const id = (n: number) => n.toString(16).padStart(32, "0");
const cle = (n: number, sig = false) => ({ id: n, cle: "QUJD", ...(sig ? { sig: "U0lH" } : {}) });

function monde() {
  const { db, d1, taille } = fauxD1();
  const sonnes: string[] = [];
  let now = 1_800_000_000_000;
  const env: Env = { DB: d1, NOW: () => now, SONNER: (c) => sonnes.push(c) };
  const appel = async (method: string, chemin: string, o: { jeton?: string; depot?: string; corps?: unknown; ip?: string } = {}) => {
    const headers: Record<string, string> = { "cf-connecting-ip": o.ip ?? "192.0.2.1" };
    if (o.jeton) headers.authorization = `Bearer ${o.jeton}`;
    if (o.depot) headers["x-depot"] = o.depot;
    const body = o.corps === undefined ? undefined : typeof o.corps === "string" ? o.corps : JSON.stringify(o.corps);
    const r = await handle(new Request(`https://r${chemin}`, { method, headers, body }), env);
    return { status: r.status, v: (await r.json()) as any };
  };
  const compte = async (jeton = s("a"), depot = s("b"), plus = {}) => {
    const corps = { jeton, depot, identite: "SUQ=", enregistrement: 7, signee: cle(1, true), kyber: cle(9, true), uniques: [cle(1), cle(2)], kyber_uniques: [cle(1, true)], ...plus };
    return appel("POST", "/comptes", { corps });
  };
  return { db, taille, env, sonnes, appel, compte, avancer: (ms: number) => (now += ms) };
}

test("création : jetons hachés, entrées invalides refusées", async () => {
  const m = monde();
  const { status, v } = await m.compte();
  assert.equal(status, 201);
  assert.match(v.id, /^[0-9a-f]{32}$/);
  assert.ok(!JSON.stringify(m.db.prepare("SELECT * FROM comptes").all()).includes(s("a")));
  assert.equal((await m.compte(s("c"), s("c"))).status, 400);
  assert.equal((await m.compte(s("c"), s("d"), { signee: cle(1) })).status, 400);
  assert.equal((await m.appel("POST", "/comptes", { corps: "pas du json" })).status, 400);
});

test("clés à usage unique : chacune servie une fois, même en parallèle, puis dernier recours", async () => {
  const m = monde();
  const { id: c } = (await m.compte()).v;
  const l = await Promise.all([1, 2, 3].map(() => m.appel("POST", `/cles/${c}`, { depot: s("b") })));
  assert.deepEqual(l.map((r) => r.v.unique?.id ?? null).sort(), [1, 2, null]);
  assert.deepEqual(l.map((r) => r.v.kyber.id).sort(), [1, 9, 9]);
  assert.deepEqual((await m.appel("GET", "/cles", { jeton: s("a") })).v, { ec: 0, kyber: 0 });
  const r = await m.appel("PUT", "/cles", { jeton: s("a"), corps: { uniques: [cle(5)], signee: cle(3, true) } });
  assert.deepEqual(r.v, { ec: 1, kyber: 0 });
  assert.equal((await m.appel("POST", `/cles/${c}`, { depot: s("b") })).v.signee.id, 3);
});

test("boîte : dépôt, renvoi sans doublon, ordre, accusé, réveil", async () => {
  const m = monde();
  const { id: c } = (await m.compte()).v;
  for (const n of [2, 1, 2]) assert.equal((await m.appel("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(n), corps: "QUJD" } })).status, 201);
  assert.deepEqual(m.sonnes, [c, c, c]);
  const l = (await m.appel("GET", "/boite", { jeton: s("a") })).v.messages;
  assert.deepEqual(l.map((x: any) => x.id), [id(2), id(1)]);
  await m.appel("DELETE", `/boite/${id(2)}`, { jeton: s("a") });
  assert.equal((await m.appel("GET", "/boite", { jeton: s("a") })).v.messages.length, 1);
});

test("cloisonnement entre comptes", async () => {
  const m = monde();
  const { id: c } = (await m.compte()).v;
  await m.compte(s("c"), s("d"));
  await m.appel("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(1), corps: "QUJD" } });
  assert.equal((await m.appel("GET", "/boite", { jeton: s("c") })).v.messages.length, 0);
  await m.appel("DELETE", `/boite/${id(1)}`, { jeton: s("c") });
  assert.equal((await m.appel("GET", "/boite", { jeton: s("a") })).v.messages.length, 1);
  // Le jeton de dépôt ne lit rien ; un mauvais jeton et un compte absent se ressemblent.
  assert.equal((await m.appel("GET", "/boite", { jeton: s("b") })).status, 401);
  const faux = await m.appel("POST", `/cles/${c}`, { depot: s("d") });
  assert.deepEqual(faux, await m.appel("POST", `/cles/${id(0)}`, { depot: s("d") }));
  assert.equal(faux.status, 403);
});

test("bornes : taille, boîte pleine, débit, expiration", async () => {
  const m = monde();
  const { id: c } = (await m.compte()).v;
  const poser = (n: number, corps = "QUJD", ip = "192.0.2.1") => m.appel("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(n), corps }, ip });
  assert.equal((await poser(1, "A".repeat(97 * 1024))).status, 413);
  for (let i = 0; i < 119; i++) await poser(i);
  assert.equal((await poser(500)).status, 429);
  assert.equal((await poser(500, "QUJD", "192.0.2.2")).status, 201);
  m.avancer(60_000);
  assert.equal((await poser(501)).status, 201);
  m.db.exec(`WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM k WHERE i<1000)
    INSERT INTO messages(compte,id,corps,recu) SELECT '${c}', 'x'||i, 'QQ==', 1800000000000 FROM k`);
  assert.equal((await poser(502)).status, 507);
  m.avancer(31 * 86_400_000);
  assert.equal((await m.appel("GET", "/boite", { jeton: s("a") })).v.messages.length, 0);
  await purger(m.env);
  for (const t of ["messages", "debits"]) assert.equal((m.db.prepare(`SELECT count(*) n FROM ${t}`).get() as any).n, 0);
});

test("fichiers : reprise sans doublon, lecture et effacement réservés au destinataire", async () => {
  const m = monde();
  const { id: c } = (await m.compte()).v;
  await m.compte(s("c"), s("d"));
  const poser = (n: unknown, corps = "QUJD", depot = s("b")) => m.appel("POST", `/fichiers/${c}`, { depot, corps: { id: id(1), n, corps } });
  const lire = async (n: unknown, jeton = s("a")) => m.appel("GET", `/fichiers/${id(1)}?n=${n}`, { jeton });
  for (const n of [0, 1, 0]) assert.equal((await poser(n)).status, 201);
  // Un morceau déposé ne se remplace pas.
  assert.equal((await poser(1, "RkFV")).status, 201);
  assert.equal((await lire(1)).v.corps, "QUJD");
  assert.equal((m.db.prepare("SELECT count(*) n FROM fichiers").get() as any).n, 2);
  assert.equal((await poser(2, "QUJD", s("d"))).status, 403);
  for (const n of [36, -1, 1.5, "0", null]) assert.equal((await poser(n)).status, 400, `${n}`);
  for (const n of [2, "", "x", "1 OR 1"]) assert.equal((await lire(n)).status, 404, `${n}`);
  assert.equal((await lire(0, s("c"))).status, 404);
  assert.equal((await lire(0, s("b"))).status, 401);
  await m.appel("DELETE", `/fichiers/${id(1)}`, { jeton: s("c") });
  assert.equal((await lire(0)).status, 200);
  await m.appel("DELETE", `/fichiers/${id(1)}`, { jeton: s("a") });
  assert.equal((await lire(0)).status, 404);
  // L'expéditeur reprend un fichier en le nommant, jamais tous.
  await poser(0);
  assert.equal((await m.appel("DELETE", `/fichiers/${c}`, { depot: s("b") })).status, 400);
  assert.equal((await m.appel("DELETE", `/fichiers/${c}?id=${id(1)}`, { depot: s("d") })).status, 403);
  await m.appel("DELETE", `/fichiers/${c}?id=${id(2)}`, { depot: s("b") });
  assert.equal((await lire(0)).status, 200);
  assert.equal((await m.appel("DELETE", `/fichiers/${c}?id=${id(1)}`, { depot: s("b") })).status, 200);
  assert.equal((await lire(0)).status, 404);
  assert.deepEqual(m.sonnes, [], "un morceau seul ne réveille personne");
});

test("fichiers : taille, quota, débit, expiration", async () => {
  const m = monde();
  const { id: c } = (await m.compte()).v;
  const poser = (f: number, n = 0, corps = "QUJD", ip = "192.0.2.1") => m.appel("POST", `/fichiers/${c}`, { depot: s("b"), corps: { id: id(f), n, corps }, ip });
  const gros = "A".repeat(983_040);
  assert.equal((await poser(1, 0, gros)).status, 201);
  assert.equal((await poser(1, 1, gros + "AAAA")).status, 413);
  // 136 morceaux pleins font 127,5 Mio : le suivant ne tient pas, un petit si.
  m.db.exec(`WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM k WHERE i<135)
    INSERT INTO fichiers(compte,id,n,corps,taille,recu) SELECT '${c}', 'x'||i, 0, 'QQ==', 983040, 1800000000000 FROM k`);
  assert.equal((await poser(2, 0, gros)).status, 507);
  assert.equal((await poser(1, 0, gros)).status, 201, "déjà là : la reprise passe même sans place");
  assert.equal((await poser(3)).status, 201);
  assert.equal((m.db.prepare("SELECT taille FROM fichiers WHERE id=?").get(id(3)) as any).taille, 16384);
  for (let i = 0; i < 235; i++) await poser(3);
  assert.equal((await poser(3)).status, 429);
  assert.equal((await poser(3, 1, "QUJD", "192.0.2.2")).status, 201);
  m.avancer(31 * 86_400_000);
  assert.equal((await m.appel("GET", `/fichiers/${id(3)}?n=0`, { jeton: s("a") })).status, 404);
  await purger(m.env);
  assert.equal((m.db.prepare("SELECT count(*) n FROM fichiers").get() as any).n, 0);
});

test("relais presque plein : fichiers refusés, messages acceptés", async () => {
  const m = monde();
  const { id: c } = (await m.compte()).v;
  m.taille.octets = 450_000_000;
  assert.equal((await m.appel("POST", `/fichiers/${c}`, { depot: s("b"), corps: { id: id(1), n: 0, corps: "QUJD" } })).status, 507);
  assert.equal((m.db.prepare("SELECT count(*) n FROM fichiers").get() as any).n, 0);
  assert.equal((await m.appel("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(1), corps: "QUJD" } })).status, 201);
});

test("débit : un /64 IPv6 compte pour une seule origine", async () => {
  assert.equal(origine("2001:db8::1"), origine("2001:0DB8:0:0:ffff:1:2:3"));
  assert.notEqual(origine("2001:db8:0:1::1"), origine("2001:db8::1"));
  assert.equal(origine("192.0.2.1"), "192.0.2.1");
  const m = monde();
  for (let i = 0; i < 10; i++) await m.appel("POST", "/comptes", { corps: {}, ip: `2001:db8::${i}` });
  assert.equal((await m.appel("POST", "/comptes", { corps: {}, ip: "2001:db8::abcd" })).status, 429);
  assert.equal((await m.appel("POST", "/comptes", { corps: {}, ip: "2001:db8:0:1::1" })).status, 400);
});

test("suppression du compte : plus rien ne reste", async () => {
  const m = monde();
  const { id: c } = (await m.compte()).v;
  await m.appel("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(1), corps: "QUJD" } });
  await m.appel("POST", `/fichiers/${c}`, { depot: s("b"), corps: { id: id(1), n: 0, corps: "QUJD" } });
  assert.equal((await m.appel("DELETE", "/comptes", { jeton: s("a") })).status, 200);
  for (const t of ["comptes", "messages", "fichiers", "cles_uniques"]) assert.equal((m.db.prepare(`SELECT count(*) n FROM ${t}`).get() as any).n, 0);
  assert.equal((await m.appel("GET", "/boite", { jeton: s("a") })).status, 401);
});
