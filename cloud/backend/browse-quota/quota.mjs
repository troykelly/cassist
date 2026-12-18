// Internal, unwired SQLite-backed Durable Object owner port. One database per tenant/environment.
export const LIMITS = Object.freeze({ windowMs: 60_000, admissions: 120, bytes: 8 * 1024 * 1024,
  payload: 64 * 1024, lifetimeMs: 5_000, releases: 240 });
const { windowMs: WINDOW, admissions: ADMISSIONS, bytes: BYTES, payload: PAYLOAD,
  lifetimeMs: LIFETIME, releases: RELEASES } = LIMITS;
const MAGIC = 0x5131;
const HEADER = 12;
const MAX_LEDGER = HEADER + 2 * ADMISSIONS + 4 * RELEASES;
const safeTime = (t) => Number.isSafeInteger(t) && t >= 0 && t <= Number.MAX_SAFE_INTEGER - WINDOW;
const requestId = (n) => Number.isInteger(n) && n > 0 && n <= 0xffffffff;
const fresh = () => ({ at: 0, admissions: [], releases: [] });
const corrupt = () => { throw Error('invalid quota ledger'); };

// Relative ages of retained events are at most 59999ms. Encode n-1 for
// positive payloads so 65536 bytes still fits in two bytes.
function encode({ at, admissions, releases }) {
  const data = new Uint8Array(HEADER + 2 * admissions.length + 4 * releases.length);
  const v = new DataView(data.buffer);
  v.setUint16(0, MAGIC);
  v.setUint8(2, admissions.length);
  v.setUint8(3, releases.length);
  v.setFloat64(4, at);
  let pos = HEADER;
  for (const t of admissions) { v.setUint16(pos, at - t); pos += 2; }
  for (const [t, n] of releases) {
    v.setUint16(pos, at - t); v.setUint16(pos + 2, n - 1); pos += 4;
  }
  return data;
}

function decode(data) {
  if (!(data instanceof Uint8Array) || data.byteLength < HEADER || data.byteLength > MAX_LEDGER) corrupt();
  const v = new DataView(data.buffer, data.byteOffset, data.byteLength);
  const na = v.getUint8(2), nr = v.getUint8(3), at = v.getFloat64(4);
  if (v.getUint16(0) !== MAGIC || !safeTime(at) || na > ADMISSIONS || nr > RELEASES ||
      data.byteLength !== HEADER + 2 * na + 4 * nr) corrupt();
  let pos = HEADER, prior = -1, total = 0;
  const stamp = () => {
    const age = v.getUint16(pos);
    pos += 2;
    const t = at - age;
    if (age >= WINDOW || t < 0 || t < prior) corrupt();
    prior = t;
    return t;
  };
  const admissions = Array.from({ length: na }, stamp);
  prior = -1;
  const releases = Array.from({ length: nr }, () => {
    const t = stamp(), n = v.getUint16(pos) + 1;
    pos += 2;
    if ((total += n) > BYTES) corrupt();
    return [t, n];
  });
  if ((na || nr) && admissions.at(-1) !== at && releases.at(-1)?.[0] !== at) corrupt();
  if (!na && !nr && at !== 0) corrupt();
  return { at, admissions, releases };
}

export const initialize = (storage) => storage.transactionSync(() => {
  storage.sql.exec(`CREATE TABLE quota (slot INTEGER PRIMARY KEY CHECK (slot = 1), ledger BLOB NOT NULL
    CHECK (typeof(ledger) = 'blob' AND length(ledger) BETWEEN ${HEADER} AND ${MAX_LEDGER}))`);
  storage.sql.exec('INSERT INTO quota VALUES (1, ?)', encode(fresh()).buffer);
});

export class BrowseQuota {
  #storage;
  #deps;
  #routes = new WeakMap();
  #permits = new Map();
  #busy = false;
  #seenClock = -1;
  #seenMono = -1;
  #fault = false;

  constructor(storage, deps) { this.#storage = storage; this.#deps = deps; }

  // Only the trusted transport creates a fresh route per verified connection.
  // Connection identities must never be reused; old sockets cannot rebind here.
  openRoute(binding) {
    if (typeof binding !== 'string' || !/^[A-Za-z0-9_-]{22,64}(?![\s\S])/.test(binding)) return null;
    const route = Object.freeze({});
    this.#routes.set(route, { binding, lastId: 0, open: true });
    return route;
  }

  closeRoute(route) {
    const leg = this.#routes.get(route);
    if (leg) leg.open = false;
  }

  #time() {
    const now = this.#deps.clock();
    if (!safeTime(now) || now < this.#seenClock) { this.#fault = true; throw Error('quota clock'); }
    this.#seenClock = now;
    return now;
  }

  #commit(kind, n, deadline) {
    return this.#storage.transactionSync(() => {
      const now = this.#time();
      if (now >= deadline) return null;
      const row = this.#storage.sql.exec('SELECT ledger FROM quota WHERE slot = 1').one();
      const state = decode(row.ledger instanceof ArrayBuffer ? new Uint8Array(row.ledger) : row.ledger);
      if (now < state.at) { this.#fault = true; throw Error('quota clock'); }
      const cutoff = now - WINDOW;
      state.admissions = state.admissions.filter((t) => t > cutoff);
      state.releases = state.releases.filter(([t]) => t > cutoff);
      if (kind === 'admit') {
        if (state.admissions.length >= ADMISSIONS) return null;
        state.admissions.push(now);
      } else {
        if (state.releases.reduce((sum, [, bytes]) => sum + bytes, 0) + n > BYTES) return null;
        if (state.releases.length >= RELEASES) { this.#fault = true; throw Error('quota release invariant'); }
        state.releases.push([now, n]);
      }
      state.at = now;
      this.#storage.sql.exec('UPDATE quota SET ledger = ? WHERE slot = 1', encode(state).buffer);
      return now;
    });
  }

  // `withFence` must synchronously hold the real authority owner through the
  // entire callback. Check independent aggregate authority before calling it;
  // a stalled/asynchronous/duplicate callback confers no additional permit.
  #guard(context, act, fallback) {
    if (this.#busy || this.#fault) return fallback;
    this.#busy = true;
    let active = true, invoked = false, value = fallback;
    try {
      this.#deps.withFence(context, () => {
        if (!active || invoked) return;
        invoked = true;
        try { value = act(); }
        catch { this.#fault = true; }
      });
      return value;
    } catch {
      this.#fault = true;
      return fallback;
    } finally {
      active = false;
      this.#busy = false;
    }
  }

  admit(route, id, ttlMs) {
    if (this.#busy || this.#fault) return null;
    const leg = this.#routes.get(route);
    if (!leg?.open || !requestId(id) || id <= leg.lastId || !Number.isInteger(ttlMs) || ttlMs < 1 || ttlMs > LIFETIME) return null;
    leg.lastId = id;
    let deadline, monoDeadline;
    try {
      deadline = this.#time() + ttlMs;
      monoDeadline = this.#mono() + ttlMs;
    } catch { this.#fault = true; return null; }
    return this.#guard({ phase: 'admit', binding: leg.binding, id, bytes: 0 }, () => {
      if (!leg.open || this.#mono() >= monoDeadline) return null;
      const now = this.#commit('admit', 0, deadline);
      if (now === null) return null;
      for (const [p, state] of this.#permits) if (state.deadline <= now) this.#permits.delete(p);
      const permit = Object.freeze({});
      this.#permits.set(permit, { leg, id, deadline, monoDeadline });
      return permit;
    }, null);
  }

  cancel(permit) { if (!this.#busy) this.#permits.delete(permit); }

  #mono() {
    const t = this.#deps.monotonicClock();
    if (!Number.isFinite(t) || t < 0 || t < this.#seenMono || t > Number.MAX_SAFE_INTEGER - LIFETIME) throw Error('quota monotonic clock');
    this.#seenMono = t;
    return t;
  }

  release(permit, payload) {
    if (this.#busy || this.#fault) return false;
    const state = this.#permits.get(permit);
    if (!state) return false;
    this.#permits.delete(permit); // consume even for denial: no retry, split or second recipient
    if (!state.leg.open || !(payload instanceof Uint8Array) || !(payload.buffer instanceof ArrayBuffer) ||
        payload.buffer.resizable || !payload.byteLength || payload.byteLength > PAYLOAD) return false;
    const n = payload.byteLength;
    return this.#guard({ phase: 'release', binding: state.leg.binding, id: state.id, deadline: state.deadline, bytes: n }, () => {
      if (!state.leg.open || this.#mono() >= state.monoDeadline || payload.byteLength !== n) return false;
      const now = this.#commit('release', n, state.deadline);
      if (now === null) return false;
      // The accounting time is the durable debit's logical release point, not
      // network delivery time. No await or permit escapes the owner fence.
      if (this.#time() >= state.deadline || this.#mono() >= state.monoDeadline || !state.leg.open || payload.byteLength !== n) return false;
      try { this.#deps.send(state.leg.binding, state.id, payload); }
      catch { return false; } // committed, delivery uncertain; never retry this permit
      return true;
    }, false);
  }
}
