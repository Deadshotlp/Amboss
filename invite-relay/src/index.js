// Amboss – Vermittlung für kurze Einladungscodes (Cloudflare Worker).
//
// Der Gastgeber hinterlegt seine Verbindungsadresse und einen zufälligen Sitzungsschlüssel und
// bekommt dafür einen Code aus 5 Buchstaben. Wer den Code eingibt, erhält beides einmalig und
// hinterlegt seine eigene Adresse, die der Gastgeber abholt. Danach reden beide direkt
// miteinander – Map-Daten laufen nie über diesen Worker.
//
//   POST /v1/new    {host, key}     → {code, owner, ttl}
//   POST /v1/join   {code, guest}   → {host, key}
//   POST /v1/poll   {code, owner}   → {guest: string | null}
//   POST /v1/cancel {code, owner}   → {}

import { DurableObject } from "cloudflare:workers";

/** ohne I und O (leicht mit 1 und 0 zu verwechseln): 24^5 ≈ 8 Millionen Codes */
const LETTERS = "ABCDEFGHJKLMNPQRSTUVWXYZ";
const CODE_LEN = 5;
const TTL = 10 * 60 * 1000;
/** nach dem Beitritt noch so lange aufheben (falls eine Antwort verloren ging) */
const AFTER_JOIN = 60 * 1000;
const WINDOW = 10 * 60 * 1000;
const MAX_FAILED_JOINS = 10;
const MAX_NEW = 30;
const MAX_BODY = 2048;

const ADDRESS = /^AMB1-[A-Za-z0-9_-]{20,64}$/;
const KEY = /^[0-9a-f]{64}$/;
const OWNER = /^[0-9a-f]{32}$/;
const CODE = new RegExp(`^[${LETTERS}]{${CODE_LEN}}$`);

function randomCode() {
  let out = "";
  while (out.length < CODE_LEN) {
    for (const b of crypto.getRandomValues(new Uint8Array(16))) {
      // 240 = 10 · 24: größere Werte verwerfen, damit alle Buchstaben gleich häufig sind
      if (b < 240 && out.length < CODE_LEN) out += LETTERS[b % LETTERS.length];
    }
  }
  return out;
}

function randomHex(bytes) {
  return [...crypto.getRandomValues(new Uint8Array(bytes))].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** Eine offene Einladung (ein Objekt je Code) */
export class Invite extends DurableObject {
  async load() {
    const inv = await this.ctx.storage.get("inv");
    return inv && inv.until > Date.now() ? inv : null;
  }

  async save(inv) {
    await this.ctx.storage.put("inv", inv);
    await this.ctx.storage.setAlarm(inv.until);
  }

  /** null, wenn der Code gerade vergeben ist */
  async create(host, key) {
    if (await this.load()) return null;
    const owner = randomHex(16);
    await this.save({ host, key, owner, guest: null, until: Date.now() + TTL });
    return owner;
  }

  async join(guest) {
    const inv = await this.load();
    if (!inv) return { error: "unknown" };
    if (inv.guest === null) {
      inv.guest = guest;
      // dem Gastgeber genug Zeit zum Abholen lassen, danach ist der Code verbraucht
      inv.until = Date.now() + AFTER_JOIN;
      await this.save(inv);
    } else if (inv.guest !== guest) {
      return { error: "used" };
    }
    return { host: inv.host, key: inv.key };
  }

  async poll(owner) {
    const inv = await this.load();
    if (!inv || inv.owner !== owner) return { error: "unknown" };
    return { guest: inv.guest };
  }

  async cancel(owner) {
    const inv = await this.load();
    if (inv && inv.owner === owner) await this.alarm();
  }

  async alarm() {
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
  }
}

/** Zähler je IP-Adresse, wird nach Ablauf des Zeitfensters gelöscht */
export class Limiter extends DurableObject {
  async blocked(kind, max) {
    return ((await this.ctx.storage.get(kind)) ?? 0) >= max;
  }

  async count(kind) {
    await this.ctx.storage.put(kind, ((await this.ctx.storage.get(kind)) ?? 0) + 1);
    if ((await this.ctx.storage.getAlarm()) === null) await this.ctx.storage.setAlarm(Date.now() + WINDOW);
  }

  async alarm() {
    await this.ctx.storage.deleteAll();
  }
}

/** IPv6: ganzes /64-Netz zählen, sonst hätte jeder Anschluss unbegrenzt viele Adressen */
export function clientNet(ip) {
  if (!ip.includes(":")) return ip;
  const [head, tail] = ip.split("::");
  const a = head ? head.split(":") : [];
  const b = tail ? tail.split(":") : [];
  if (ip.includes("::")) while (a.length + b.length < 8) a.push("0");
  return a.concat(b).slice(0, 4).map((p) => p.replace(/^0+(?=.)/, "").toLowerCase()).join(":");
}

const json = (status, body) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", "cache-control": "no-store" } });
const fail = (status, error) => json(status, { error });

async function readBody(request) {
  if (Number(request.headers.get("content-length") ?? 0) > MAX_BODY) return null;
  const text = await request.text();
  if (text.length > MAX_BODY) return null;
  try {
    const v = JSON.parse(text);
    return v && typeof v === "object" ? v : null;
  } catch {
    return null;
  }
}

const matches = (re, v) => typeof v === "string" && re.test(v);

export default {
  async fetch(request, env) {
    const path = new URL(request.url).pathname;
    if (request.method === "GET" && path === "/") return new Response("Amboss invite relay: OK\n");
    if (request.method !== "POST") return fail(404, "not_found");
    const body = await readBody(request);
    if (!body) return fail(400, "bad_request");

    const invite = (code) => env.INVITE.get(env.INVITE.idFromName(code));
    const limiter = env.LIMITER.get(env.LIMITER.idFromName(clientNet(request.headers.get("cf-connecting-ip") ?? "?")));

    switch (path) {
      case "/v1/new": {
        if (!matches(ADDRESS, body.host) || !matches(KEY, body.key)) return fail(400, "bad_request");
        if (await limiter.blocked("new", MAX_NEW)) return fail(429, "too_many");
        await limiter.count("new");
        for (let i = 0; i < 10; i++) {
          const code = randomCode();
          const owner = await invite(code).create(body.host, body.key);
          if (owner) return json(200, { code, owner, ttl: TTL / 1000 });
        }
        return fail(503, "busy");
      }
      case "/v1/join": {
        if (!matches(CODE, body.code) || !matches(ADDRESS, body.guest)) return fail(400, "bad_request");
        if (await limiter.blocked("join", MAX_FAILED_JOINS)) return fail(429, "too_many");
        const r = await invite(body.code).join(body.guest);
        if (r.error) {
          await limiter.count("join");
          return fail(r.error === "used" ? 409 : 404, r.error);
        }
        return json(200, r);
      }
      case "/v1/poll": {
        if (!matches(CODE, body.code) || !matches(OWNER, body.owner)) return fail(400, "bad_request");
        const r = await invite(body.code).poll(body.owner);
        return r.error ? fail(404, r.error) : json(200, r);
      }
      case "/v1/cancel": {
        if (!matches(CODE, body.code) || !matches(OWNER, body.owner)) return fail(400, "bad_request");
        await invite(body.code).cancel(body.owner);
        return json(200, {});
      }
      default:
        return fail(404, "not_found");
    }
  },
};
