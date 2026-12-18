// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import { BrowseQuota, LIMITS } from '../browse-quota/quota.mjs';
import { limits as artworkLimits } from '../artwork-index/index.mjs';
import { admissionScope } from '../remote-browse/gate.mjs';
import { lookupRequest } from '../remote-browse/protocol.mjs';
import { createArtworkComposition } from './composition.mjs';

// Internal, one trusted serialized owner per tenant/environment. withOwner
// must hold CURRENT tenant authority AND a hard aggregate service grant
// throughout its synchronous callback, including any final native send.
// No public endpoint, authority issuer, service cap, or asynchronous permit.
export function createMeteredBrowse(options, keys, { storage, withOwner, clock, monotonicClock, send }) {
  if (![withOwner, clock, monotonicClock, send].every(fn => typeof fn === 'function')) throw Error('missing owner ports');
  const composition = createArtworkComposition(options, keys);
  const routes = new WeakMap();
  let active = null, admission = null, jobs = 0;

  function live(op, sample) {
    const now = clock(), mono = monotonicClock();
    if (!sample || !Number.isSafeInteger(now) || !Number.isSafeInteger(sample.now) || sample.now > now || sample.now < op.last ||
        !Number.isSafeInteger(sample.generation) || sample.generation <= 0 ||
        now >= op.deadline || !Number.isFinite(mono) || mono < 0 || mono >= op.monoDeadline || !op.leg.open || op.closed ||
        op.signal?.aborted || sample.snapshot?.connection !== op.leg.binding) return false;
    const scope = admissionScope(op.request, sample.snapshot, now);
    if (!scope) return false;
    op.last = sample.now;
    if (!op.scope) {
      op.scope = scope;
      op.generation = sample.generation;
      op.deadline = Math.min(op.deadline, sample.snapshot.validUntil);
    }
    return sample.generation === op.generation && now < op.deadline &&
      Object.keys(scope).every(k => scope[k] === op.scope[k]);
  }

  function enter(op, phase, bytes, callback) {
    if (active || op.closed) return undefined;
    let accepting = true, entered = false, value;
    try {
      withOwner(Object.freeze({ binding: op.leg.binding, id: op.id, request: op.request,
        phase, bytes, deadline: op.deadline }), sample => {
        if (!accepting || entered) return;
        entered = true;
        if (!live(op, sample)) return;
        const frame = { op, phase, bytes, sample, charged: false, sent: false, payload: null };
        active = frame;
        try { value = callback(sample); }
        finally { active = null; }
      });
      return value;
    } catch { return undefined; }
    finally { accepting = false; }
  }

  const quota = new BrowseQuota(storage, {
    clock, monotonicClock,
    withFence(context, callback) {
      if (context.phase === 'admit') {
        const op = admission;
        if (!op || op.id !== context.id || op.leg.binding !== context.binding) return;
        return enter(op, 'admit', 0, callback);
      }
      const frame = active;
      if (!frame || frame.phase !== 'release' || frame.charged || !frame.payload ||
          context.binding !== frame.op.leg.binding || context.id !== frame.op.id ||
          context.bytes !== frame.bytes || !live(frame.op, frame.sample)) return;
      // Already holding the very same final authority AND aggregate budget
      // fence. Never reacquire a lock/RPC or authorize from a saved sample.
      frame.charged = true;
      return callback();
    },
    send(binding, id, bytes) {
      const frame = active;
      if (!frame || !frame.charged || frame.sent || frame.op.leg.binding !== binding || frame.op.id !== id ||
          frame.bytes !== bytes.byteLength || frame.payload !== bytes || !live(frame.op, frame.sample)) throw Error('fenced send');
      frame.sent = true;
      if (send(binding, id, bytes) !== true) throw Error('delivery uncertain');
      frame.op.delivered = true;
    },
  });

  function openRoute(binding) {
    // Binding is a verified, unique transport incarnation; caller must not
    // rebind an old route or resume uncertain work after owner reconstruction.
    const internal = quota.openRoute(binding);
    if (!internal) return null;
    const route = Object.freeze({});
    routes.set(route, { internal, binding, open: true, running: null });
    return route;
  }

  function closeRoute(route) {
    const leg = routes.get(route);
    if (!leg) return;
    leg.open = false;
    quota.closeRoute(leg.internal);
    leg.running?.cancel();
  }

  async function open({route, id, ttlMs, input, signal}) {
    const leg = routes.get(route);
    if (!leg?.open || leg.running || active || admission || jobs >= artworkLimits.fills || signal?.aborted ||
        !Number.isInteger(ttlMs) || ttlMs <= 0 || ttlMs > LIMITS.lifetimeMs) return null;
    // Validate the closed request before a quota write; only parser-owned
    // route projections skip a second parse in the underlying composition.
    const request = lookupRequest(input);
    if (!request) return null;
    let start, mono;
    try { start = clock(); mono = monotonicClock(); }
    catch { return null; }
    if (!Number.isSafeInteger(start) || start <= 0 || start > Number.MAX_SAFE_INTEGER - 60_000 ||
        !Number.isFinite(mono) || mono < 0 || mono > Number.MAX_SAFE_INTEGER - LIMITS.lifetimeMs) return null;
    const op = { leg, id, request, signal, deadline: start + ttlMs, monoDeadline: mono + ttlMs,
      last: start, closed: false, permit: null, conversation: null, opening: true, working: false };
    function cancel() {
      op.closed = true;
      quota.cancel(op.permit);
      op.conversation?.cancel();
      signal?.removeEventListener('abort', cancel);
      if (!op.working && !op.opening && leg.running === op) { leg.running = null; jobs--; }
      return false;
    }
    op.cancel = cancel;
    leg.running = op;
    jobs++;
    signal?.addEventListener('abort', cancel, {once:true});
    try {
      admission = op;
      try { op.permit = quota.admit(leg.internal, id, ttlMs); }
      finally { admission = null; }
      if (!op.permit || op.closed) { cancel(); return null; }
      op.conversation = await composition.open({ input: request, signal, deadline:op.deadline,
        onClose: cancel,
        fence(action, {stage, bytes, cutoff}) {
          if (cutoff !== undefined) op.deadline = Math.min(op.deadline, cutoff);
          return enter(op, stage, bytes, action);
        },
        deliver(bytes) {
          const frame = active;
          if (!frame || frame.op !== op || frame.phase !== 'release' || frame.payload ||
              frame.bytes !== bytes.byteLength) return false;
          frame.payload = bytes;
          try { return quota.release(op.permit, bytes); }
          finally { frame.payload = null; }
        },
      });
      if (!op.conversation || op.closed) { cancel(); return null; }
      return Object.freeze({
        challenge() {
          if (op.closed || op.working) { cancel(); return null; }
          const result = op.conversation.challenge();
          if (!result) cancel();
          return result;
        },
        async accept(reply, channel, body) {
          if (op.closed || op.working) return cancel();
          op.working = true;
          try {
            const ok = await op.conversation.accept(reply, channel, body);
            if (!ok) return cancel();
            // The quota's release callback consumed the permit; cancel/fence
            // this conversation rather than offering any second response.
            if (op.closed || op.delivered) cancel();
            return true;
          } finally {
            op.working = false;
            if (op.closed) cancel();
          }
        },
        cancel,
      });
    } catch { cancel(); return null; }
    finally { op.opening = false; if (op.closed) cancel(); }
  }
  return Object.freeze({ openRoute, closeRoute, open });
}
