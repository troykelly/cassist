// Cloudflare-compatible hibernatable DO core. Private upgrade is injected;
// this module has no public Worker entry or auth fallback.
import { decodeApp, encodeHello, encodeError, encodeCapabilities, utf8Fits as fits } from './app-wire.mjs';
import { encodeEngineRead, decodeEngineResult, ENGINE_FRAME_LIMIT } from './engine-wire.mjs';
const MAX_CLIENTS = 16;
const MAX_PENDING = 1;
const MAX_SHARD_PENDING = 64;
// One connection's equal share of the shard's unsettled authority calls. Not
// shared per controller: then one of its apps could get another one closed.
const MAX_APP_CALLS = MAX_SHARD_PENDING / MAX_CLIENTS;
const MAX_TIMEOUT_MS = 5000;
const APP_LIMIT = 8192;
const ENGINE_LIMIT = 69632;
const opaque = (x) => typeof x === 'string' && /^[A-Za-z0-9_-]{16,96}$/.test(x);
const u32 = (x) => Number.isInteger(x) && x > 0 && x <= 0xffffffff;
const attachmentKeys = ['v', 'leg', 'authority', 'route', 'generation', 'instance', 'expires', 'high', 'next', 'pending'];
const validAttachment = (a, inbound = false) => a && typeof a === 'object' &&
  Object.keys(a).length === attachmentKeys.length + (!inbound && a.leg === 'app' ? 2 : 1) &&
  attachmentKeys.every((k) => Object.hasOwn(a, k)) && opaque(a.lease) &&
  a.v === 1 && (a.leg === 'app' || a.leg === 'engine') &&
  ['authority', 'route', 'generation'].every((k) => opaque(a[k])) &&
  typeof a.instance === 'string' && /^[A-Za-z0-9_-]{1,64}(?![\s\S])/.test(a.instance) &&
  Number.isSafeInteger(a.expires) && a.expires > 0 && (a.high === 0 || u32(a.high)) &&
  (a.next === 0 || u32(a.next)) && typeof a.pending === 'boolean' &&
  (a.leg === 'engine' ? a.high === 0 && !a.pending : a.next === 0 && (inbound || opaque(a.engineLease)));
const sameRoute = (a, b) => a.route === b.route && a.generation === b.generation && a.instance === b.instance;
const boundApp = (a,b) => sameRoute(a,b) && a.engineLease === b.lease;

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

  async #withAuthority(input, release, s) {
    if (this.#authorityCalls >= MAX_SHARD_PENDING || s?.calls >= MAX_APP_CALLS) return undefined;
    this.#authorityCalls++;
    if (s) s.calls++;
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
      if (s) s.calls--;
    }
  }

  // The only way this relay ends a leg. The runtime keeps listing a socket
  // whose peer withholds its Close reply, so clear the recovery metadata of
  // this exact socket before trying the close. If an engine's metadata cannot
  // be cleared, the authority row denies recovery of its spent lease instead;
  // that is a no-op for any lease other than the current one, so a late event
  // from an old socket cannot reach its replacement.
  #close(socket, binding = this.#sockets.get(socket)?.attachment) {
    try {
      // A socket still listed after an earlier pass is already null: nothing
      // to recover, so nothing to write. A failed read never skips the clear.
      if (this.#sockets.has(socket) || !this.#cleared(socket)) socket.serializeAttachment(null);
    }
    catch {
      binding ??= this.#attachment(socket);
      if (binding?.leg === 'engine') this.#deps.retireEngineLease?.(binding);
    }
    finally {
      this.#forget(socket);
      try { socket.close(1008); } catch { /* already closed */ }
    }
  }

  #cleared(socket) {
    try { return socket.deserializeAttachment() === null; }
    catch { return false; }
  }

  #open(socket) {
    try { return socket.readyState === 1; }
    catch { return false; /* unable to establish a usable native leg */ }
  }

  // Admission counts only legs this instance adopted and could still use.
  // Everything else is retired by the caller, never merely left uncounted.
  // A socket whose clear and close were both lost stays open with a readable
  // attachment, so neither of those alone proves it live. Adoption excludes it
  // here. The composed owner needs neither other check: every committed
  // authority change runs invalidateAuthority (or faults the owner) before any
  // new engine lease can be admitted, which drops the apps of the old engine.
  // The standalone core has no such step and does need boundApp: an engine
  // whose transport ended can leave the list before its close event arrives,
  // so a replacement is admitted while its apps are still adopted.
  #live(socket, engine) {
    const a = this.#sockets.has(socket) && this.#attachment(socket);
    return !!a && this.#open(socket) && (a.leg === 'engine' || (!!engine && boundApp(a, engine))) &&
      (!this.#deps.recoverAuthority || this.#deps.recoverAuthority(a, engine) === true);
  }

  #canUseEngine(socket) {
    if (this.#engine !== socket) return false;
    if (this.#open(socket)) return true;
    this.#close(socket);
    return false;
  }

  #adopt(socket, attachment) {
    this.#sockets.set(socket, { attachment, busy: undefined, calls: 0, notices: new Set() });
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

  // Detach every read past its deadline. Whoever removes a pending entry owns
  // its one terminal reply, so the caller must pass the result to #expire once
  // it is outside any authority release.
  #prune(now) {
    let late;
    for (const [id, p] of this.#pending) {
      if (now < p.deadline) continue;
      const s = this.#sockets.get(p.app);
      if (s) { s.notices.add(p); (late ??= []).push(p); }
      this.#remove(id);
    }
    return late;
  }

  // With a synchronous owner every reply is sent before this returns. Never
  // rejects; await it so that the event outlasts the notice.
  #expire(late) { return Promise.all(late.map((p) => this.#timeout(p))); }

  async #timeout(p) {
    const s = this.#sockets.get(p.app);
    if (!s) return;
    s.notices.add(p);
    let done = p.cancelled;
    // The binding, socket and engine checks below repeat what dispatch checked
    // and #forget enforces: ending an engine closes its apps. They stay so that
    // no change there can send a reply on a leg that was replaced or closed
    // while the owner was deciding.
    try {
      const a = !done && this.#attachment(p.app), b = a && this.#attachment(p.engine);
      if (b && boundApp(a, b)) done = await this.#withAuthority(
        { stage: 'error', peer: a, engine: b, op: p.op, deadline: p.deadline }, () => {
          if (p.cancelled || this.#sockets.get(p.app) !== s) return true;
          if (this.#engine !== p.engine) return false;
          const wall = this.#deps.wallClock();
          if (a.expires <= wall || b.expires <= wall) return false;
          s.notices.delete(p);
          this.#idle(p.app, s);
          return this.#sendError(p.app, p.appId, 'deadline_exceeded');
        }, s);
      s.notices.delete(p);
      if (done) this.#idle(p.app, s);
    } catch { done = false; /* this app alone could not be told */ }
    if (!done && this.#sockets.get(p.app) === s) this.#close(p.app);
  }

  #remove(id) {
    const p = this.#pending.get(id);
    if (!p) return;
    this.#pending.delete(id);
    const s = this.#sockets.get(p.app);
    if (!s) return;
    try { this.#idle(p.app, s); }
    catch { this.#close(p.app); }
  }

  // Clear the recovery marker once this app has no request in admission, no
  // expiry notice still to be sent and no read outstanding.
  #idle(socket, s) {
    if (!s.attachment.pending || s.busy || s.notices.size || this.#sockets.get(socket) !== s) return;
    for (const p of this.#pending.values()) if (p.app === socket) return;
    const update = { ...s.attachment, pending: false };
    socket.serializeAttachment(update);
    s.attachment = update;
  }

  // Admission of one request ends when its outcome is decided, not when the
  // owner's promise settles: by then the app may have its answer already and
  // have sent its next request, whose own turn must not be ended here.
  #admitted(socket, s, turn) {
    if (s.busy === turn) s.busy = undefined;
    this.#idle(socket, s);
  }

  #init() {
    if (this.#initialized) return;
    this.#initialized = true;
    const engines = this.#ctx.getWebSockets('engine');
    let e;
    for (const socket of engines) {
      const candidate = this.#attachment(socket);
      if (candidate?.leg !== 'engine' || (this.#deps.recoverAuthority && this.#deps.recoverAuthority(candidate) !== true)) {
        this.#close(socket, candidate);
        continue;
      }
      if (e) {
        // Never choose a winner from ambiguous recovery, including when a
        // particular attachment remains enumerable after a failed close. Use
        // the exact already-validated bindings, not fallible rereads.
        const first = this.#engine;
        // Once the current spent lease has two recoverable sockets, persist
        // its retirement even if these two attachment clears both succeed.
        // Other enumerated sockets may be unreadable and survive close.
        this.#deps.retireEngineLease?.(e);
        if (candidate.lease !== e.lease) this.#deps.retireEngineLease?.(candidate);
        this.#close(first,e);
        this.#close(socket,candidate);
        for (const peer of engines) if (peer !== first && peer !== socket) this.#close(peer);
        break;
      }
      e = candidate;
      this.#engine = socket;
      this.#adopt(this.#engine, e);
    }
    if (this.#engine) this.#canUseEngine(this.#engine);
    let recovered = 0;
    const leases = new Set();
    for (const socket of this.#ctx.getWebSockets('app')) {
      const a = this.#attachment(socket);
      if (!this.#engine || !a || a.leg !== 'app' || a.pending || !this.#open(socket) || !boundApp(a, e) ||
          recovered >= MAX_CLIENTS || (a.lease && leases.has(a.lease)) ||
          (this.#deps.recoverAuthority && this.#deps.recoverAuthority(a, e) !== true)) this.#close(socket);
      else {
        recovered++;
        if (a.lease) leases.add(a.lease);
        this.#adopt(socket, a);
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
      const denied = new Response(null, { status: 403 });
      const a = peer && { ...peer, high: 0, next: peer.leg === 'engine' ? 1 : 0, pending: false };
      if (!validAttachment(a,true) || !(a.expires > d.wallClock())) return denied;
      // All state checks, upgrade and first hello are inside the authoritative
      // generation fence; never await or log inside the release closure.
      this.#init();
      const engine = this.#engine;
      const b = engine && this.#attachment(engine);
      if (a.leg === 'app') {
        if (!b || !sameRoute(a,b)) return denied;
        a.engineLease = b.lease;
      }
      return await this.#withAuthority({ stage: 'upgrade', peer: a, engine: b, verified: peer }, accept => {
        if (!(a.expires > d.wallClock())) return denied;
        if (a.leg === 'app' && (b.expires <= d.wallClock() || !this.#canUseEngine(engine))) return denied;
        const rolePeers = this.#ctx.getWebSockets(a.leg);
        let livePeers = 0;
        for (const incumbent of rolePeers) {
          if (this.#live(incumbent, b)) livePeers++;
          else this.#close(incumbent);
        }
        if (a.leg === 'engine' ? livePeers !== 0 : livePeers >= MAX_CLIENTS) return denied;
        if (a.leg === 'app' && (this.#engine !== engine || b.expires <= d.wallClock())) return denied;
        // Every refusal above is side-effect free for the presented lease.
        // The owner spends it here, immediately before native allocation.
        if (accept !== undefined && accept() !== true) return denied;
        const pair = d.webSocketPair();
        const [client, server] = [pair[0], pair[1]];
        try {
          this.#ctx.acceptWebSocket(server, [a.leg]);
          server.serializeAttachment(a);
          this.#adopt(server, a);
          if (a.leg === 'engine') this.#engine = server;
          else {
            const hello = encodeHello(a, MAX_PENDING);
            if (!fits(hello, ENGINE_LIMIT)) throw new Error('invalid hello');
            server.send(hello);
          }
          return d.upgradeResponse(client, a.leg);
        } catch {
          this.#close(server, a);
          return denied;
        }
      }) ?? denied;
    } catch { return new Response(null, { status: 403 }); }
    finally { this.#upgrades--; }
  }

  async webSocketMessage(socket, message) {
    const start = this.#deps.monotonicClock();
    const late = this.#prune(start);
    const told = late && this.#expire(late);
    try { await this.#message(socket, message, start); }
    finally { if (told) await told; }
  }

  async #message(socket, message, start) {
    const a = this.#attachment(socket);
    this.#init();
    const s = this.#sockets.get(socket);
    if (!a || !fits(message, a.leg === 'app' ? APP_LIMIT : ENGINE_FRAME_LIMIT)) {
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
    const turn = s.busy = { cancelling: undefined, told: undefined };
    try {
      await this.#app(socket, a, s, turn, message, start);
      this.#admitted(socket, s, turn);
    } catch { this.#close(socket); }
    // Other apps' notices never hold up this app, only this event.
    if (turn.told) await turn.told;
  }

  #cancel(socket, s, appId) {
    if (s.busy && s.attachment.high === appId) s.busy.cancelling = appId;
    for (const p of s.notices) if (p.appId === appId) p.cancelled = true;
    for (const p of this.#pending.values()) {
      if (p.app === socket && p.appId === appId) { p.cancelled = true; break; }
    }
  }

  async #app(socket, a, s, turn, message, start) {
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
    if (!b || !boundApp(a, b)) { this.#close(socket); return; }
    const deadline = start + m.timeoutMs;
    const op = m.op;
    const expired = () => turn.cancelling === m.id || this.#sendError(socket, m.id, 'deadline_exceeded');
    let late, outcome, released = false;
    const decide = () => {
      const now = d.monotonicClock();
      if (this.#sockets.get(socket) !== s || this.#engine !== engine ||
          a.expires <= d.wallClock() || b.expires <= d.wallClock()) return false;
      const remaining = Math.floor(deadline - now);
      if (turn.cancelling === m.id || remaining <= 0) return expired();
      if (m.error) return this.#sendError(socket, m.id, m.error);
      late = this.#prune(now);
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
      const wire = encodeEngineRead(b, id, remaining);
      if (!wire) return false;
      if (d.monotonicClock() >= deadline) return expired();
      if (!this.#canUseEngine(engine)) return false;
      const engineNext = { ...es.attachment, next: id < 0xffffffff ? id + 1 : 0 };
      engine.serializeAttachment(engineNext);
      es.attachment = engineNext;
      this.#pending.set(id, { app: socket, appId: m.id, authority: a.authority, engine, deadline, op });
      try { engine.send(wire); }
      catch {
        // This call only sees a bounded, canonical string (never invalid
        // app input). A throw leaves delivery uncertain; never retry it.
        this.#close(engine);
        return true;
      }
      // A successful return only submits bytes to the runtime. A transition
      // to CLOSING/CLOSED may accompany it without an exception or delivery.
      this.#canUseEngine(engine);
      return true;
    };
    const release = () => {
      released = true;
      const decided = decide();
      if (decided) this.#admitted(socket, s, turn);
      return decided;
    };
    const stage = m.error && d.recoverAuthority ? 'error' : 'dispatch';
    try { outcome = await this.#withAuthority({ stage, peer: a, engine: b, op, deadline }, release, s); }
    finally { if (late) turn.told = this.#expire(late); }
    if (!released && d.monotonicClock() >= deadline && this.#sockets.get(socket) === s) {
      // The owner refused without saying why, and nothing was sent. The read
      // is over either way: ask only whether this app may still be told.
      turn.told = this.#timeout({ app: socket, appId: m.id, engine, deadline, op, cancelled: turn.cancelling === m.id });
    } else if (!outcome) this.#close(socket);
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
    const m = decodeEngineResult(b,message);
    if (!m || m.type !== 'private-result' || !u32(m.id)) { this.#close(socket); return; }
    const p = this.#pending.get(m.id);
    if (!p || p.engine !== socket || p.settling) return;
    if (p.cancelled) { this.#remove(m.id); return; }
    p.settling = true;
    let released = false;
    const a = this.#attachment(p.app);
    if (!a || !boundApp(a, b)) { this.#close(p.app); return; }
    const result = await this.#withAuthority({ stage: 'result', peer: a, engine: b, op: p.op, deadline: p.deadline }, () => {
      released = true;
      if (this.#pending.get(m.id) !== p || this.#engine !== socket || !this.#sockets.has(p.app)) return 'gone';
      this.#remove(m.id);
      if (p.cancelled) return 'gone';
      if (!this.#sockets.has(p.app)) return 'gone';
      if (a.expires <= d.wallClock() || b.expires <= d.wallClock()) return 'denied';
      if (!this.#canUseEngine(socket)) return 'gone';
      const wire = encodeCapabilities(p.appId, a.instance, m);
      if (!fits(wire, ENGINE_LIMIT)) return 'denied';
      try {
        if (d.monotonicClock() >= p.deadline) this.#sendError(p.app, p.appId, 'deadline_exceeded');
        else p.app.send(wire);
      }
      catch { this.#close(p.app); return 'gone'; }
      return 'sent';
    }, this.#sockets.get(p.app));
    if (!released && d.monotonicClock() >= p.deadline) {
      // As in #app, unless another event already pruned and reported it.
      if (this.#pending.get(m.id) !== p) return;
      const told = this.#timeout(p); // Owes the notice before the entry goes.
      this.#remove(m.id);
      await told;
    } else if (!result || result === 'denied') this.#close(p.app);
  }

  webSocketClose(socket) {
    this.#init();
    this.#close(socket);
  }
  webSocketError(socket) { this.webSocketClose(socket); }
}
