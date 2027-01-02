import assert from "node:assert/strict";
import { test } from "node:test";
import { handle, origin, purge, type Env } from "../src/index.ts";
import { fakeD1 } from "./dev-server.ts";

const s = (c: string) => c.repeat(64);
const id = (n: number) => n.toString(16).padStart(32, "0");
const key = (n: number, sig = false) => ({ id: n, cle: "QUJD", ...(sig ? { sig: "U0lH" } : {}) });

function world() {
  const { db, d1, size } = fakeD1();
  const rung: string[] = [];
  let now = 1_800_000_000_000;
  const env: Env = { DB: d1, NOW: () => now, RING: (c) => rung.push(c) };
  const call = async (method: string, path: string, o: { jeton?: string; depot?: string; corps?: unknown; ip?: string } = {}) => {
    const headers: Record<string, string> = { "cf-connecting-ip": o.ip ?? "192.0.2.1" };
    if (o.jeton) headers.authorization = `Bearer ${o.jeton}`;
    if (o.depot) headers["x-depot"] = o.depot;
    const body = o.corps === undefined ? undefined : typeof o.corps === "string" ? o.corps : JSON.stringify(o.corps);
    const r = await handle(new Request(`https://r${path}`, { method, headers, body }), env);
    return { status: r.status, v: (await r.json()) as any };
  };
  const account = async (jeton = s("a"), depot = s("b"), plus = {}) => {
    const corps = { jeton, depot, identite: "SUQ=", enregistrement: 7, signee: key(1, true), kyber: key(9, true), uniques: [key(1), key(2)], kyber_uniques: [key(1, true)], ...plus };
    return call("POST", "/comptes", { corps });
  };
  return { db, size, env, rung, call, account, advance: (ms: number) => (now += ms) };
}

test("creation: tokens hashed, invalid entries refused", async () => {
  const m = world();
  const { status, v } = await m.account();
  assert.equal(status, 201);
  assert.match(v.id, /^[0-9a-f]{32}$/);
  assert.ok(!JSON.stringify(m.db.prepare("SELECT * FROM comptes").all()).includes(s("a")));
  assert.equal((await m.account(s("c"), s("c"))).status, 400);
  assert.equal((await m.account(s("c"), s("d"), { signee: key(1) })).status, 400);
  assert.equal((await m.call("POST", "/comptes", { corps: "not json" })).status, 400);
});

test("one-time keys: each served once, even in parallel, then last resort", async () => {
  const m = world();
  const { id: c } = (await m.account()).v;
  const l = await Promise.all([1, 2, 3].map(() => m.call("POST", `/cles/${c}`, { depot: s("b") })));
  assert.deepEqual(l.map((r) => r.v.unique?.id ?? null).sort(), [1, 2, null]);
  assert.deepEqual(l.map((r) => r.v.kyber.id).sort(), [1, 9, 9]);
  assert.deepEqual((await m.call("GET", "/cles", { jeton: s("a") })).v, { ec: 0, kyber: 0 });
  const r = await m.call("PUT", "/cles", { jeton: s("a"), corps: { uniques: [key(5)], signee: key(3, true) } });
  assert.deepEqual(r.v, { ec: 1, kyber: 0 });
  assert.equal((await m.call("POST", `/cles/${c}`, { depot: s("b") })).v.signee.id, 3);
});

test("mailbox: drop, resend without duplicates, order, receipt, wake-up", async () => {
  const m = world();
  const { id: c } = (await m.account()).v;
  for (const n of [2, 1, 2]) assert.equal((await m.call("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(n), corps: "QUJD" } })).status, 201);
  assert.deepEqual(m.rung, [c, c, c]);
  const l = (await m.call("GET", "/boite", { jeton: s("a") })).v.messages;
  assert.deepEqual(l.map((x: any) => x.id), [id(2), id(1)]);
  await m.call("DELETE", `/boite/${id(2)}`, { jeton: s("a") });
  assert.equal((await m.call("GET", "/boite", { jeton: s("a") })).v.messages.length, 1);
});

test("accounts are kept apart", async () => {
  const m = world();
  const { id: c } = (await m.account()).v;
  await m.account(s("c"), s("d"));
  await m.call("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(1), corps: "QUJD" } });
  assert.equal((await m.call("GET", "/boite", { jeton: s("c") })).v.messages.length, 0);
  await m.call("DELETE", `/boite/${id(1)}`, { jeton: s("c") });
  assert.equal((await m.call("GET", "/boite", { jeton: s("a") })).v.messages.length, 1);
  // The drop token reads nothing; a wrong token and a missing account look alike.
  assert.equal((await m.call("GET", "/boite", { jeton: s("b") })).status, 401);
  const faux = await m.call("POST", `/cles/${c}`, { depot: s("d") });
  assert.deepEqual(faux, await m.call("POST", `/cles/${id(0)}`, { depot: s("d") }));
  assert.equal(faux.status, 403);
});

test("limits: size, full mailbox, rate, expiry", async () => {
  const m = world();
  const { id: c } = (await m.account()).v;
  const drop = (n: number, corps = "QUJD", ip = "192.0.2.1") => m.call("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(n), corps }, ip });
  assert.equal((await drop(1, "A".repeat(97 * 1024))).status, 413);
  for (let i = 0; i < 119; i++) await drop(i);
  assert.equal((await drop(500)).status, 429);
  assert.equal((await drop(500, "QUJD", "192.0.2.2")).status, 201);
  m.advance(60_000);
  assert.equal((await drop(501)).status, 201);
  m.db.exec(`WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM k WHERE i<1000)
    INSERT INTO messages(compte,id,corps,recu) SELECT '${c}', 'x'||i, 'QQ==', 1800000000000 FROM k`);
  assert.equal((await drop(502)).status, 507);
  m.advance(31 * 86_400_000);
  assert.equal((await m.call("GET", "/boite", { jeton: s("a") })).v.messages.length, 0);
  await purge(m.env);
  for (const t of ["messages", "debits"]) assert.equal((m.db.prepare(`SELECT count(*) n FROM ${t}`).get() as any).n, 0);
});

test("files: resume without duplicates, reading and erasing kept for the recipient", async () => {
  const m = world();
  const { id: c } = (await m.account()).v;
  await m.account(s("c"), s("d"));
  const drop = (n: unknown, corps = "QUJD", depot = s("b")) => m.call("POST", `/fichiers/${c}`, { depot, corps: { id: id(1), n, corps } });
  const read = async (n: unknown, jeton = s("a")) => m.call("GET", `/fichiers/${id(1)}?n=${n}`, { jeton });
  for (const n of [0, 1, 0]) assert.equal((await drop(n)).status, 201);
  // A dropped chunk can't be replaced.
  assert.equal((await drop(1, "RkFV")).status, 201);
  assert.equal((await read(1)).v.corps, "QUJD");
  assert.equal((m.db.prepare("SELECT count(*) n FROM fichiers").get() as any).n, 2);
  assert.equal((await drop(2, "QUJD", s("d"))).status, 403);
  for (const n of [36, -1, 1.5, "0", null]) assert.equal((await drop(n)).status, 400, `${n}`);
  for (const n of [2, "", "x", "1 OR 1"]) assert.equal((await read(n)).status, 404, `${n}`);
  assert.equal((await read(0, s("c"))).status, 404);
  assert.equal((await read(0, s("b"))).status, 401);
  await m.call("DELETE", `/fichiers/${id(1)}`, { jeton: s("c") });
  assert.equal((await read(0)).status, 200);
  await m.call("DELETE", `/fichiers/${id(1)}`, { jeton: s("a") });
  assert.equal((await read(0)).status, 404);
  // The sender takes back a file by naming it, never all of them.
  await drop(0);
  assert.equal((await m.call("DELETE", `/fichiers/${c}`, { depot: s("b") })).status, 400);
  assert.equal((await m.call("DELETE", `/fichiers/${c}?id=${id(1)}`, { depot: s("d") })).status, 403);
  await m.call("DELETE", `/fichiers/${c}?id=${id(2)}`, { depot: s("b") });
  assert.equal((await read(0)).status, 200);
  assert.equal((await m.call("DELETE", `/fichiers/${c}?id=${id(1)}`, { depot: s("b") })).status, 200);
  assert.equal((await read(0)).status, 404);
  assert.deepEqual(m.rung, [], "a chunk alone wakes nobody");
});

test("files: size, quota, rate, expiry", async () => {
  const m = world();
  const { id: c } = (await m.account()).v;
  const drop = (f: number, n = 0, corps = "QUJD", ip = "192.0.2.1") => m.call("POST", `/fichiers/${c}`, { depot: s("b"), corps: { id: id(f), n, corps }, ip });
  const big = "A".repeat(983_040);
  assert.equal((await drop(1, 0, big)).status, 201);
  assert.equal((await drop(1, 1, big + "AAAA")).status, 413);
  // 136 full chunks make 127.5 MiB: the next one doesn't fit, a small one does.
  m.db.exec(`WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM k WHERE i<135)
    INSERT INTO fichiers(compte,id,n,corps,taille,recu) SELECT '${c}', 'x'||i, 0, 'QQ==', 983040, 1800000000000 FROM k`);
  assert.equal((await drop(2, 0, big)).status, 507);
  assert.equal((await drop(1, 0, big)).status, 201, "already there: resuming works even without room");
  assert.equal((await drop(3)).status, 201);
  assert.equal((m.db.prepare("SELECT taille FROM fichiers WHERE id=?").get(id(3)) as any).taille, 16384);
  for (let i = 0; i < 235; i++) await drop(3);
  assert.equal((await drop(3)).status, 429);
  assert.equal((await drop(3, 1, "QUJD", "192.0.2.2")).status, 201);
  m.advance(31 * 86_400_000);
  assert.equal((await m.call("GET", `/fichiers/${id(3)}?n=0`, { jeton: s("a") })).status, 404);
  await purge(m.env);
  assert.equal((m.db.prepare("SELECT count(*) n FROM fichiers").get() as any).n, 0);
});

test("relay almost full: files refused, messages accepted", async () => {
  const m = world();
  const { id: c } = (await m.account()).v;
  m.size.bytes = 450_000_000;
  assert.equal((await m.call("POST", `/fichiers/${c}`, { depot: s("b"), corps: { id: id(1), n: 0, corps: "QUJD" } })).status, 507);
  assert.equal((m.db.prepare("SELECT count(*) n FROM fichiers").get() as any).n, 0);
  assert.equal((await m.call("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(1), corps: "QUJD" } })).status, 201);
});

test("rate: an IPv6 /64 counts as a single origin", async () => {
  assert.equal(origin("2001:db8::1"), origin("2001:0DB8:0:0:ffff:1:2:3"));
  assert.notEqual(origin("2001:db8:0:1::1"), origin("2001:db8::1"));
  assert.equal(origin("192.0.2.1"), "192.0.2.1");
  const m = world();
  for (let i = 0; i < 10; i++) await m.call("POST", "/comptes", { corps: {}, ip: `2001:db8::${i}` });
  assert.equal((await m.call("POST", "/comptes", { corps: {}, ip: "2001:db8::abcd" })).status, 429);
  assert.equal((await m.call("POST", "/comptes", { corps: {}, ip: "2001:db8:0:1::1" })).status, 400);
});

test("account deletion: nothing is left", async () => {
  const m = world();
  const { id: c } = (await m.account()).v;
  await m.call("POST", `/boite/${c}`, { depot: s("b"), corps: { id: id(1), corps: "QUJD" } });
  await m.call("POST", `/fichiers/${c}`, { depot: s("b"), corps: { id: id(1), n: 0, corps: "QUJD" } });
  assert.equal((await m.call("DELETE", "/comptes", { jeton: s("a") })).status, 200);
  for (const t of ["comptes", "messages", "fichiers", "cles_uniques"]) assert.equal((m.db.prepare(`SELECT count(*) n FROM ${t}`).get() as any).n, 0);
  assert.equal((await m.call("GET", "/boite", { jeton: s("a") })).status, 401);
});
