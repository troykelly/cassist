// SPDX-License-Identifier: LicenseRef-Aperim-Commercial

import { confirms, id, indexFor, lookupRequest, MAX_BODY, parsePage } from './protocol.mjs';
import { validThumbnail } from './png.mjs';

// Supplied only by a trusted authority transaction, never from request JSON.
// A generation changes on any change to the corresponding effective access.
const fields = ['environment', 'tenant', 'viewer', 'device', 'session', 'engine',
  'registration', 'connection', 'membership', 'entitlement', 'account', 'library',
  'role', 'permission', 'rights', 'revision', 'key'];
const required = ['authenticated', 'deviceApproved', 'registered', 'connected',
  'paid', 'member', 'canBrowse', 'enabled', 'visible', 'cleared', 'withinQuota'];
const time = value => Number.isSafeInteger(value) && value > 0;
const hash = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);

function descriptorInput(record, scope) {
  return new TextEncoder().encode(JSON.stringify(['descriptor/1', scope,
    record.index, record.digest, record.createdAt, record.expiresAt]));
}

async function verifyRecord(record, key, scope) {
  if (!hash(record.tag)) return false;
  const tag = Uint8Array.from(record.tag.match(/../g), pair => parseInt(pair, 16));
  return crypto.subtle.verify('HMAC', key, tag, descriptorInput(record, scope));
}

function copyBody(body) {
  if (!(body instanceof Uint8Array) || !(body.buffer instanceof ArrayBuffer) ||
      !body.byteLength || body.byteLength > MAX_BODY) return null;
  return new Uint8Array(body);
}

async function digestOf(body) {
  const bytes = await crypto.subtle.digest('SHA-256', body);
  return Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('');
}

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

// Pure admission check for a privately parsed request; not an authority grant.
export function admissionScope(request, state, now) {
  return binding(state, request, now);
}

// A lookup is not permission to decrypt. Re-open on any invalidation. The
// adapter must supply fresh state under its revocation fence at each step.
export async function openLookup(input, state, key, now, installPrivate) {
  const request = lookupRequest(input);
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
  async function start(record, live, at, descriptorKey, bridge) {
    if (closed) return null;
    closed = true;
    if (at < last || !same(live, at)) return null;
    last = at;
    const hit = record !== null;
    if (!descriptorKey || descriptorKey === key || descriptorKey.algorithm?.name !== 'HMAC' ||
        descriptorKey.algorithm.hash.name !== 'SHA-256' || descriptorKey.algorithm.length < 256 ||
        descriptorKey.extractable) return null;
    let digest = null;
    const retention = Math.min(at + 900_000, validUntil, live.validUntil);
    let deadline = Math.min(at + 5_000, retention);
    if (hit) {
      if (!record) return null;
      record = { index: record.index, digest: record.digest, createdAt: record.createdAt,
        expiresAt: record.expiresAt, tag: record.tag };
      if (record.index !== index || !hash(record.digest) ||
          !time(record.createdAt) || record.createdAt > at || !time(record.expiresAt) ||
          record.expiresAt <= at || record.expiresAt - record.createdAt > 900_000) return null;
      try {
        if (!await verifyRecord(record, descriptorKey, scope)) return null;
      } catch {
        return null;
      }
      deadline = Math.min(deadline, record.expiresAt);
      digest = record.digest;
    }
    const phases = hit ? ['decrypt', 'release'] : ['fill', 'publish', 'release'];
    let pending = null;
    let retained = null;
    let busy = false;
    let failed = false;
    let decoding = null;
    let staged = null;
    function abort() {
      failed = true;
      pending = retained = staged = null;
      decoding?.abort();
      return false;
    }
    function current(snapshot, when) {
      if (when < last || when >= deadline || !same(snapshot, when)) return false;
      last = when;
      deadline = Math.min(deadline, snapshot.validUntil);
      return true;
    }
    function challenge(snapshot, when) {
      if (busy || failed || pending || staged || !phases.length || !current(snapshot, when)) {
        abort();
        return null;
      }
      const nonce = 'nonce_' + crypto.randomUUID().replaceAll('-', '');
      pending = Object.freeze({ v: 1, nonce, connection: scope.connection, index,
        phase: phases.shift(), digest, expiresAt: deadline, scope, request });
      return pending;
    }
    // The synchronous callbacks run within the trusted adapter's revocation
    // fence. A true result records a completed decision, never a later permit.
    async function accept(reply, channel, read, body, decide) {
      const expected = pending;
      pending = null;
      if (busy || failed || !expected || channel !== scope.connection) return abort();
      busy = true;
      try {
        const proof = confirms(reply, expected);
        if (!proof) return abort();
        const phase = expected.phase;
        const incoming = phase === 'fill' || (hit && phase === 'release');
        if (!incoming && body !== undefined) return abort();
        const privateRead = bridge && hit && phase === 'release';
        if (privateRead && body !== undefined) return abort();
        const owned = incoming ? (privateRead ? bridge.takeDecoded() : copyBody(body)) : retained;
        if (incoming) {
          if (!owned || !owned.byteLength || owned.byteLength > MAX_BODY ||
              (request.op !== 'thumbnail' && !parsePage(owned, request))) return abort();
          if (await digestOf(owned) !== proof.digest || failed) return abort();
          if (request.op === 'thumbnail') {
            decoding = new AbortController();
            if (!await validThumbnail(owned, decoding.signal)) return abort();
          }
        } else if (phase !== 'decrypt' && !owned) {
          return abort();
        }
        let descriptor = null;
        if (phase === 'publish') {
          const data = { index, digest, createdAt: at, expiresAt: retention };
          const mac = await crypto.subtle.sign('HMAC', descriptorKey, descriptorInput(data, scope));
          descriptor = Object.freeze({ ...data, tag: Array.from(new Uint8Array(mac), b => b.toString(16).padStart(2, '0')).join('') });
        }
        if (incoming && !privateRead && (body.byteLength !== owned.byteLength ||
            owned.some((byte, n) => byte !== body[n]))) return abort();
        // The only retained copy stays private and unmodified until release.
        // Each subsequent confirms() independently binds the new proof to
        // this digest. Never share a view of retained bytes with publish.
        if (phase === 'fill') {
          digest = proof.digest;
          retained = owned;
        }
        if (phase === 'release') retained = null;
        const commit = (snapshot, when) => {
          if (failed || !current(snapshot, when) || (descriptor && descriptor.expiresAt > snapshot.validUntil)) return false;
          if (bridge && phase === 'publish') {
            // The private bridge owns the alias; no plaintext enters a port.
            staged = descriptor;
            return bridge.prepare(owned, descriptor) === true && !failed;
          }
          const handoff = phase === 'publish' ? new Uint8Array(owned) : phase === 'release' ? owned : null;
          const decided = bridge ? decide(phase, handoff, snapshot, descriptor, when) : decide(phase, handoff, snapshot, descriptor);
          return decided === true && !failed;
        };
        if (bridge) {
          if (bridge.fence(commit, phase, phase === 'release' ? owned.byteLength : 0, expected.expiresAt) !== true) return abort();
        } else {
          const { snapshot, when } = read();
          if (!commit(snapshot, when)) return abort();
        }
        return true;
      } catch {
        return abort();
      } finally {
        decoding = null;
        busy = false;
      }
    }
    function finishPublish(descriptor, snapshot, when) {
      if (failed || busy || !staged || staged !== descriptor || !current(snapshot, when) ||
          descriptor.expiresAt > snapshot.validUntil) return abort();
      staged = null;
      return true;
    }
    return Object.freeze({ challenge, accept, cancel: abort, ...(bridge ? {
      check: (snapshot, when) => !failed && current(snapshot, when), finishPublish,
    } : {}) });
  }
  installPrivate?.(Object.freeze({ sameScope: (live, at) => at >= now && same(live, at), start }));
  return Object.freeze({ index, start: (record, live, at, descriptorKey) => start(record, live, at, descriptorKey) });
}
