// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Closed private engine-leg v1. Authentication and binding precede these frames.
export const ENGINE_PROTOCOL = 'cassist.engine.capabilities.v1';
export const ENGINE_FRAME_LIMIT = 512;
const opaque = x => typeof x === 'string' && /^[A-Za-z0-9_-]{16,96}(?![\s\S])/.test(x);
const instance = x => typeof x === 'string' && /^[A-Za-z0-9_-]{1,64}(?![\s\S])/.test(x);
const integer = (x, max) => Number.isSafeInteger(x) && x > 0 && x <= max;
const ticket = x => integer(x, 0xffffffff);
const exact = (x, keys) => x !== null && typeof x === 'object' && !Array.isArray(x) &&
  Object.keys(x).length === keys.length && keys.every(k => Object.hasOwn(x,k));

// Only trusted installation and the recovered engine attachment supply these
// values. The lease alias is nonsecret and binds one connection, not a bearer.
export function engineBinding(b) {
  if (!b || !opaque(b.route) || !opaque(b.generation) || !instance(b.instance) || !opaque(b.lease)) return null;
  return Object.freeze({route:b.route,generation:b.generation,instance:b.instance,lease:b.lease});
}
function matches(m,b) {
  return m.route === b.route && m.generation === b.generation && m.instance === b.instance && m.lease === b.lease;
}
function readFrame(b,id,timeoutMs) {
  return {v:1,type:'private-read',...b,id,op:'engine.capabilities',timeoutMs};
}
function resultFrame(b,id,maxSessions,maxQueueEntries) {
  return {v:1,type:'private-result',...b,id,maxSessions,maxQueueEntries};
}
function parse(text) {
  // All accepted representations are ASCII; reject rather than transcoding.
  if (typeof text !== 'string' || text.length > ENGINE_FRAME_LIMIT || !/^[\x20-\x7e]+(?![\s\S])/.test(text)) return null;
  try { return JSON.parse(text); } catch { return null; }
}
function encode(frame) {
  const text = JSON.stringify(frame);
  return text.length <= ENGINE_FRAME_LIMIT ? text : null;
}
export function encodeEngineRead(binding,id,timeoutMs) {
  const b = engineBinding(binding);
  return b && ticket(id) && integer(timeoutMs,5000) ? encode(readFrame(b,id,timeoutMs)) : null;
}
export function decodeEngineRead(binding,text) {
  const b = engineBinding(binding), m = parse(text);
  if (!b || !m || m.v !== 1 || m.type !== 'private-read' || m.op !== 'engine.capabilities' ||
      !matches(m,b) || !ticket(m.id) || !integer(m.timeoutMs,5000)) return null;
  const frame = readFrame(b,m.id,m.timeoutMs);
  // A reconstructed canonical spelling rejects duplicate keys, unknown fields,
  // exponent/fraction numbers, whitespace and escaped identifiers.
  return encode(frame) === text ? frame : null;
}
export function encodeEngineResult(binding,id,limits) {
  const b = engineBinding(binding);
  return b && ticket(id) && exact(limits,['maxSessions','maxQueueEntries']) &&
    integer(limits.maxSessions,32) && integer(limits.maxQueueEntries,128)
    ? encode(resultFrame(b,id,limits.maxSessions,limits.maxQueueEntries)) : null;
}
export function decodeEngineResult(binding,text) {
  const b = engineBinding(binding), m = parse(text);
  if (!b || !m || m.v !== 1 || m.type !== 'private-result' || !matches(m,b) || !ticket(m.id) ||
      !integer(m.maxSessions,32) || !integer(m.maxQueueEntries,128)) return null;
  const frame = resultFrame(b,m.id,m.maxSessions,m.maxQueueEntries);
  return encode(frame) === text ? frame : null;
}

// Binds an already authenticated, negotiated, outbound socket lifetime. The
// installer owns transport bounds, local registration/authority and disconnect.
// `withCapabilities` is a synchronous local owner fence: invoke release once
// with current safe limits only while the exact binding is live. It must not
// await, cache stale data, query providers, or release after revocation. It
// returns exactly what release returned. A read whose own deadline passed is
// dropped without a frame and its ticket stays spent; anything else that stops
// a reply ends the leg.
export function bindEngineCapabilities({binding, socket, wallClock, monotonicClock, withCapabilities}) {
  const b = engineBinding(binding);
  const expires = binding?.expires;
  if (!b || !integer(expires,Number.MAX_SAFE_INTEGER) || socket?.protocol !== ENGINE_PROTOCOL ||
      socket.readyState !== 1 || typeof wallClock !== 'function' || typeof monotonicClock !== 'function' ||
      typeof withCapabilities !== 'function') throw Error('invalid installed engine leg');
  let live = true, busy = false, high = 0, lastWall = 0, lastMono = 0;
  function close() {
    if (!live) return;
    live = false;
    // Browser/WHATWG clients may only originate application codes or 1000.
    try { socket.close(4008); } catch { /* already gone */ }
  }
  function clock() {
    const wall = wallClock(), mono = monotonicClock();
    if (!integer(wall,Number.MAX_SAFE_INTEGER) || wall < lastWall || wall >= expires ||
        !Number.isFinite(mono) || mono < lastMono) return null;
    lastWall = wall; lastMono = mono;
    return mono;
  }
  function receive(text) {
    if (!live) return false;
    if (busy) { close(); return false; }
    busy = true;
    try {
      const started = clock(), m = decodeEngineRead(b,text);
      if (started === null || !m || m.id <= high) { close(); return false; }
      high = m.id;
      const deadline = started + m.timeoutMs;
      let active = true, sent = false, late = false;
      try {
        // The callback cannot be retained and cannot send a duplicate reply.
        const outcome = withCapabilities(b, limits => {
          if (!active) return false;
          active = false;
          const wire = encodeEngineResult(b,m.id,limits);
          const now = clock();
          if (!wire || !live || now === null || socket.readyState !== 1) return false;
          if (now >= deadline) { late = true; return false; }
          socket.send(wire);
          sent = true;
          return true;
        });
        if (outcome === true && sent) return true;
        // Only the deadline of this one read passed, under live authority.
        if (outcome === false && late && live) return false;
        // Unsupported thenables never authorize a later release. Consume a
        // rejected promise to avoid a process-level unhandled rejection.
        if (outcome && typeof outcome.then === 'function') Promise.resolve(outcome).catch(()=>{});
      } finally { active = false; }
    } catch { /* coarse failure; never log wire data */ }
    finally { busy = false; }
    close();
    return false;
  }
  return Object.freeze({receive,close});
}
