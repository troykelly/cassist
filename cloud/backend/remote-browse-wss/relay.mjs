// Cloudflare-compatible hibernatable DO core. Private upgrade and codecs are
// deliberately injected; this module has no public Worker entry or auth fallback.
import { decodeApp, encodeHello, encodeError, encodeCapabilities, utf8Fits as fits } from './app-wire.mjs';
const MAX_CLIENTS = 16;
const MAX_PENDING = 1;
const MAX_SHARD_PENDING = 64;
const MAX_TIMEOUT_MS = 5000;
const APP_LIMIT = 8192;
const ENGINE_LIMIT = 69632;
const opaque = (x) => typeof x === 'string' && /^[A-Za-z0-9_-]{16,96}$/.test(x);
const u32 = (x) => Number.isInteger(x) && x > 0 && x <= 0xffffffff;
const attachmentKeys = ['v', 'leg', 'authority', 'route', 'generation', 'instance', 'expires', 'high', 'next', 'pending'];
const validAttachment = (a) => a && typeof a === 'object' &&
  Object.keys(a).length === attachmentKeys.length + Number(Object.hasOwn(a, 'lease')) &&
  attachmentKeys.every((k) => Object.hasOwn(a, k)) && (!Object.hasOwn(a, 'lease') || opaque(a.lease)) &&
  a.v === 1 && (a.leg === 'app' || a.leg === 'engine') &&
  ['authority', 'route', 'generation'].every((k) => opaque(a[k])) &&
  typeof a.instance === 'string' && /^[A-Za-z0-9_-]{1,64}(?![\s\S])/.test(a.instance) &&
  Number.isSafeInteger(a.expires) && a.expires > 0 && (a.high === 0 || u32(a.high)) &&
  (a.next === 0 || u32(a.next)) && typeof a.pending === 'boolean' &&
  (a.leg === 'engine' ? a.high === 0 && !a.pending : a.next === 0);
const sameRoute = (a, b) => a.route === b.route && a.generation === b.generation && a.instance === b.instance;

export class BrowseRelay {
  #ctx;
  #deps;
  #sockets = new Map();
  #pending = new Map();
  #engine;
  #initialized = false;
  #authorityCalls = 0;
  #upgrades = 0;

  constructor(ctx, deps) {
    this.#ctx = ctx;
    this.#deps = deps;
  }

  #attachment(socket) {
    try {
      const a = socket.deserializeAttachment();
      return validAttachment(a) && a.expires > this.#deps.wallClock() ? a : null;
    } catch { return null; }
  }

  async #withAuthority(input, release) {
    if (this.#authorityCalls >= MAX_SHARD_PENDING) return undefined;
    this.#authorityCalls++;
    let active = true;
    try {
      return await this.#deps.withAuthority(input, accept => {
        if (!active) return undefined;
        active = false;
        return release(accept);
      });
    } finally {
      active = false;
      this.#authorityCalls--;
    }
  }

  #close(socket) {
    this.#forget(socket);
    try { socket.close(1008); } catch { /* already closed */ }
  }

  #forget(socket) {
    this.#sockets.delete(socket);
    if (this.#engine === socket) {
      this.#engine = undefined;
      for (const [peer, s] of this.#sockets) {
        if (s.attachment.leg === 'app') this.#close(peer);
      }
    }
    for (const [id, p] of this.#pending) {
      if (p.engine === socket) this.#remove(id);
      else if (p.app === socket) p.cancelled = true;
    }
  }

  #prune(now) {
    for (const [id, p] of this.#pending) if (now >= p.deadline) this.#remove(id);
  }

  #remove(id) {
    const p = this.#pending.get(id);
    if (!p) return;
    this.#pending.delete(id);
    const s = this.#sockets.get(p.app);
    if (s?.attachment.pending && ![...this.#pending.values()].some((q) => q.app === p.app)) {
      const update = { ...s.attachment, pending: false };
      try { p.app.serializeAttachment(update); s.attachment = update; }
      catch { this.#close(p.app); }
    }
  }

  #init() {
    if (this.#initialized) return;
    this.#initialized = true;
    const engines = this.#ctx.getWebSockets('engine');
    const e = engines.length === 1 && this.#attachment(engines[0]);
    if (e?.leg === 'engine' && (!this.#deps.recoverAuthority || this.#deps.recoverAuthority(e) === true)) {
      this.#engine = engines[0];
      this.#sockets.set(this.#engine, { attachment: e, busy: false });
    } else {
      for (const socket of engines) this.#close(socket);
    }
    let recovered = 0;
    const leases = new Set();
    for (const socket of this.#ctx.getWebSockets('app')) {
      const a = this.#attachment(socket);
      if (!this.#engine || !a || a.leg !== 'app' || a.pending || !sameRoute(a, e) ||
          recovered >= MAX_CLIENTS || (a.lease && leases.has(a.lease)) ||
          (this.#deps.recoverAuthority && this.#deps.recoverAuthority(a, e) !== true)) this.#close(socket);
      else {
        recovered++;
        if (a.lease) leases.add(a.lease);
        this.#sockets.set(socket, { attachment: a, busy: false });
      }
    }
  }

  // Trusted same-owner mutation event. Recover existing runtime attachments
  // under the committed projection even if this instance has not received a
  // socket event yet. Revocation acknowledgement follows local fencing.
  invalidateAuthority() {
    if (!this.#deps.recoverAuthority) return;
    this.#init();
    const e = this.#engine && this.#attachment(this.#engine);
    if (this.#engine && (!e || this.#deps.recoverAuthority(e) !== true)) this.#close(this.#engine);
    // Retry an earlier close that never reached the runtime, even when the
    // in-memory authorization map already forgot that socket. Never re-adopt.
    for (const socket of this.#ctx.getWebSockets('engine')) if (socket !== this.#engine) this.#close(socket);
    for (const socket of this.#ctx.getWebSockets('app')) {
      const s = this.#sockets.get(socket);
      if (!this.#engine || !s || this.#deps.recoverAuthority(s.attachment, e) !== true) this.#close(socket);
    }
  }

  // `verifyUpgrade` must authenticate BOTH endpoint kinds and return only a
  // fresh attachment for this private DO's registration. No caller claims.
  async fetch(request) {
    const d = this.#deps;
    if (this.#upgrades >= MAX_CLIENTS + 1) return new Response(null, { status: 503 });
    this.#upgrades++;
    try {
      const peer = await d.verifyUpgrade(request);
      const a = peer && { ...peer, high: 0, next: peer.leg === 'engine' ? 1 : 0, pending: false };
      if (!validAttachment(a) || !(a.expires > d.wallClock())) return new Response(null, { status: 403 });
      const denied = new Response(null, { status: 403 });
      // All state checks, upgrade and first hello are inside the authoritative
      // generation fence; never await or log inside the release closure.
      this.#init();
      const engine = this.#engine;
      const b = engine && this.#attachment(engine);
      if (a.leg === 'app' && (!b || !sameRoute(a, b))) return denied;
      return await this.#withAuthority({ stage: 'upgrade', peer: a, engine: b, verified: peer }, accept => {
        if (!(a.expires > d.wallClock())) return denied;
        const rolePeers = this.#ctx.getWebSockets(a.leg);
        let livePeers = 0;
        for (const incumbent of rolePeers) {
          if (this.#attachment(incumbent)) livePeers++;
          else this.#close(incumbent);
        }
        if (a.leg === 'engine' ? livePeers !== 0 : livePeers >= MAX_CLIENTS) return denied;
        if (a.leg === 'app' && (this.#engine !== engine || b.expires <= d.wallClock())) return denied;
        if (accept !== undefined && accept() !== true) return denied;
        const pair = d.webSocketPair();
        const [client, server] = [pair[0], pair[1]];
        try {
          this.#ctx.acceptWebSocket(server, [a.leg]);
          server.serializeAttachment(a);
          this.#sockets.set(server, { attachment: a, busy: false });
          if (a.leg === 'engine') this.#engine = server;
          else {
            const hello = encodeHello(a, MAX_PENDING);
            if (!fits(hello, ENGINE_LIMIT)) throw new Error('invalid hello');
            server.send(hello);
          }
          return d.upgradeResponse(client, a.leg);
        } catch {
          this.#close(server);
          return denied;
        }
      }) ?? denied;
    } catch { return new Response(null, { status: 403 }); }
    finally { this.#upgrades--; }
  }

  async webSocketMessage(socket, message) {
    const d = this.#deps;
    const start = d.monotonicClock();
    this.#prune(start);
    const a = this.#attachment(socket);
    this.#init();
    const s = this.#sockets.get(socket);
    if (!a || !fits(message, a.leg === 'app' ? APP_LIMIT : ENGINE_LIMIT)) {
      this.#close(socket);
      return;
    }
    if (!s) return;
    if (a.leg === 'engine') {
      try { await this.#result(socket, a, message); }
      catch { this.#close(socket); }
      return;
    }
    if (s.busy) {
      try {
        const m = decodeApp(message);
        if (m?.type === 'cancel' && u32(m.id)) this.#cancel(socket, s, m.id);
        else this.#close(socket);
      } catch { this.#close(socket); }
      return;
    }
    s.busy = true;
    try {
      await this.#app(socket, a, s, message, start);
    } catch { this.#close(socket); }
    finally { s.busy = false; s.cancelling = undefined; }
  }

  #cancel(socket, s, appId) {
    if (s.busy && s.attachment.high === appId) s.cancelling = appId;
    for (const p of this.#pending.values()) {
      if (p.app === socket && p.appId === appId) { p.cancelled = true; break; }
    }
  }

  async #app(socket, a, s, message, start) {
    const d = this.#deps;
    // The approved closed protocol implementation is a mandatory adapter.
    // This slice is limited to capabilities (no catalogue or asset forwarding).
    const m = decodeApp(message);
    if (!m || !u32(m.id)) { this.#close(socket); return; }
    if (m.type === 'cancel') {
      this.#cancel(socket, s, m.id);
      return;
    }
    if (m.type !== 'request' || !u32(m.timeoutMs) || m.timeoutMs > MAX_TIMEOUT_MS || m.id <= s.attachment.high) {
      this.#close(socket); return;
    }
    const high = { ...s.attachment, high: m.id, pending: true };
    socket.serializeAttachment(high);
    s.attachment = high;
    const engine = this.#engine;
    const b = engine && this.#attachment(engine);
    if (!b || !sameRoute(a, b)) { this.#close(socket); return; }
    const deadline = start + m.timeoutMs;
    const op = m.op;
    const outcome = await this.#withAuthority({ stage: m.error && d.recoverAuthority ? 'error' : 'dispatch', peer: a, engine: b, op, deadline }, () => {
      const now = d.monotonicClock();
      if (this.#sockets.get(socket) !== s || this.#engine !== engine ||
          a.expires <= d.wallClock() || b.expires <= d.wallClock()) return false;
      const remaining = Math.floor(deadline - now);
      if (s.cancelling === m.id || remaining <= 0 || m.error) {
        const idle = { ...s.attachment, pending: false };
        socket.serializeAttachment(idle);
        s.attachment = idle;
      }
      if (s.cancelling === m.id) return true;
      if (remaining <= 0) return this.#sendError(socket, m.id, 'deadline_exceeded');
      if (m.error) return this.#sendError(socket, m.id, m.error);
      this.#prune(now);
      let outstanding = 0;
      let controllerOutstanding = 0;
      for (const p of this.#pending.values()) {
        if (p.app === socket && !p.cancelled) outstanding++;
        if (p.authority === a.authority) controllerOutstanding++;
      }
      const es = this.#sockets.get(engine);
      const id = es?.attachment.next;
      if (outstanding >= MAX_PENDING || controllerOutstanding >= 8 ||
          this.#pending.size >= MAX_SHARD_PENDING || !u32(id)) return false;
      const wire = d.encodeEngineRequest({ id, op, timeoutMs: remaining, peer: a, engine: b });
      if (!fits(wire, APP_LIMIT) || d.monotonicClock() >= deadline) return false;
      const engineNext = { ...es.attachment, next: id < 0xffffffff ? id + 1 : 0 };
      engine.serializeAttachment(engineNext);
      es.attachment = engineNext;
      this.#pending.set(id, { app: socket, appId: m.id, authority: a.authority, engine, deadline, op });
      try { engine.send(wire); }
      catch (e) { this.#remove(id); throw e; }
      return true;
    });
    if (!outcome) this.#close(socket);
  }

  #sendError(socket, id, code) {
    const wire = encodeError(id, code);
    if (!fits(wire, APP_LIMIT)) return false;
    socket.send(wire);
    return true;
  }

  async #result(socket, b, message) {
    const d = this.#deps;
    if (this.#engine !== socket) { this.#close(socket); return; }
    const m = d.decodeEngine(message);
    if (!m || m.type !== 'private-result' || !u32(m.id)) { this.#close(socket); return; }
    const p = this.#pending.get(m.id);
    if (!p || p.engine !== socket || p.settling) return;
    if (p.cancelled) { this.#remove(m.id); return; }
    p.settling = true;
    const a = this.#attachment(p.app);
    if (!a || !sameRoute(a, b)) { this.#close(p.app); return; }
    const result = await this.#withAuthority({ stage: 'result', peer: a, engine: b, op: p.op, deadline: p.deadline }, () => {
      if (this.#pending.get(m.id) !== p || this.#engine !== socket || !this.#sockets.has(p.app)) return 'gone';
      this.#remove(m.id);
      if (p.cancelled) return 'gone';
      if (!this.#sockets.has(p.app)) return 'gone';
      if (a.expires <= d.wallClock() || b.expires <= d.wallClock()) return 'denied';
      if (d.monotonicClock() >= p.deadline) return 'gone';
      const wire = encodeCapabilities(p.appId, a.instance, m);
      if (!fits(wire, ENGINE_LIMIT)) return 'denied';
      if (d.monotonicClock() >= p.deadline) return 'gone';
      p.app.send(wire);
      return 'sent';
    });
    if (!result || result === 'denied') this.#close(p.app);
  }

  webSocketClose(socket) { this.#init(); this.#close(socket); }
  webSocketError(socket) { this.#init(); this.#close(socket); }
}
