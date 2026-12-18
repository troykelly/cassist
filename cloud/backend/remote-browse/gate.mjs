// SPDX-License-Identifier: LicenseRef-Aperim-Commercial

import { confirms, id, indexFor, parseRequest } from './protocol.mjs';

// Supplied only by a trusted authority transaction, never from request JSON.
// A generation changes on any change to the corresponding effective access.
const fields = ['environment', 'tenant', 'viewer', 'device', 'session', 'engine',
  'registration', 'connection', 'membership', 'entitlement', 'account', 'library',
  'role', 'permission', 'rights', 'revision', 'key'];
const required = ['authenticated', 'deviceApproved', 'registered', 'connected',
  'paid', 'member', 'canBrowse', 'enabled', 'visible', 'cleared', 'withinQuota'];
const time = value => Number.isSafeInteger(value) && value > 0;
const hash = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);

function binding(state, request, now) {
  if (!time(now) || !state || !time(state.validUntil) || now >= state.validUntil ||
      state.library !== request.library || state.operation !== request.op ||
      state.item !== (request.item ?? null) || state.art !== (request.art ?? null) ||
      state.cursor !== (request.cursor ?? null) || state.query !== (request.query ?? null) ||
      required.some(k => state[k] !== true) ||
      (request.op === 'thumbnail' && state.canViewImage !== true)) return null;
  const scope = {};
  for (const k of fields) {
    const value = state[k];
    if (!id(value, k)) return null;
    scope[k] = value;
  }
  return Object.freeze(scope);
}

// A lookup is not permission to decrypt. Re-open on any invalidation. The
// adapter must supply fresh state under its revocation fence at each step.
export async function openLookup(bytes, state, key, now) {
  const request = parseRequest(bytes);
  if (!request) return null;
  const scope = binding(state, request, now);
  if (!scope) return null;
  const validUntil = state.validUntil;
  const index = await indexFor(key, scope, request);
  const same = (live, at) => at < validUntil &&
    JSON.stringify(binding(live, request, at)) === JSON.stringify(scope);
  let last = now;
  let closed = false;

  // Values from an authenticated cache descriptor, or exactly null on miss.
  // No fallback to miss on a mismatched object, invalid tag or stale metadata.
  function start(record, live, at) {
    if (closed) return null;
    closed = true;
    if (at < last || !same(live, at)) return null;
    last = at;
    const hit = record !== null;
    let digest = null;
    let deadline = Math.min(at + 5_000, validUntil, live.validUntil);
    if (hit) {
      if (!record || record.index !== index || !hash(record.digest) ||
          !time(record.createdAt) || record.createdAt > at || !time(record.expiresAt) ||
          record.expiresAt <= at || record.expiresAt - record.createdAt > 900_000) return null;
      deadline = Math.min(deadline, record.expiresAt);
      digest = record.digest;
    }
    const phases = hit ? ['decrypt', 'release'] : ['fill', 'publish', 'release'];
    let pending = null;
    function current(snapshot, when) {
      if (when < last || when >= deadline || !same(snapshot, when)) return false;
      last = when;
      deadline = Math.min(deadline, snapshot.validUntil);
      return true;
    }
    function challenge(snapshot, when) {
      if (pending || !phases.length || !current(snapshot, when)) {
        pending = null;
        phases.length = 0;
        return null;
      }
      const nonce = 'nonce_' + crypto.randomUUID().replaceAll('-', '');
      pending = Object.freeze({ v: 1, nonce, connection: scope.connection, index,
        phase: phases.shift(), digest, expiresAt: deadline, scope, request });
      return pending;
    }
    // Call at the serialized decision point. No transferable permission is
    // returned. The caller must also verify the actual authenticated channel.
    function accept(reply, channel, snapshot, when, checkedDigest) {
      const expected = pending;
      pending = null;
      if (expected && channel === scope.connection && current(snapshot, when)) {
        const proof = confirms(reply, expected);
        if (proof && proof.digest === checkedDigest) {
          digest = proof.digest;
          return true;
        }
      }
      phases.length = 0;
      return false;
    }
    return Object.freeze({ challenge, accept });
  }
  return Object.freeze({ index, start });
}
