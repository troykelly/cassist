// SPDX-License-Identifier: LicenseRef-Aperim-Commercial

const decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });
const encoder = new TextEncoder();
export const MAX_BODY = 65536;
export const MAX_REQUEST = 4096;

export function id(value, kind) {
  return typeof value === 'string' && value.length === kind.length + 33 &&
    value.startsWith(`${kind}_`) && /^[0-9a-f]{32}$/.test(value.slice(kind.length + 1));
}

function text(value, max) {
  return typeof value === 'string' && value.length > 0 && value.length <= max &&
    value.isWellFormed() && value.trim().length > 0 && !/[\p{Cc}<>]/u.test(value);
}

// Reconstruct only expected fields in wire order. Reject duplicates, extras,
// BOM, non-canonical escapes and invalid UTF-8 even when JSON.parse accepts them.
function parse(bytes, limit, project) {
  if (!(bytes instanceof Uint8Array) || bytes.byteLength > limit) return null;
  try {
    const raw = decoder.decode(bytes);
    const result = project(JSON.parse(raw));
    return result && JSON.stringify(result) === raw ? Object.freeze(result) : null;
  } catch {
    return null;
  }
}

export function parseRequest(bytes) {
  return parse(bytes, MAX_REQUEST, ({ v, op, library, item, cursor, query, art }) => {
    if (v !== 1 || !id(library, 'library')) return null;
    switch (op) {
      case 'list':
        return (item === null || id(item, 'item')) && (cursor === null || id(cursor, 'cursor'))
          ? { v, op, library, item, cursor } : null;
      case 'search':
        return text(query, 128) && (cursor === null || id(cursor, 'cursor'))
          ? { v, op, library, query, cursor } : null;
      case 'detail':
        return id(item, 'item') ? { v, op, library, item } : null;
      case 'thumbnail':
        return id(item, 'item') && id(art, 'art') ? { v, op, library, item, art } : null;
      default:
        return null;
    }
  });
}

// Only the exact frozen, scalar-only projection from a successful route check
// can skip parsing. A copy, proxy or deserialised object has no provenance.
const routed = new WeakSet();
export function lookupRequest(input) {
  if (routed.has(input)) return input;
  const request = parseRequest(input);
  if (request) routed.add(request);
  return request;
}

export function parseRoute(method, target, bytes) {
  if (method !== 'POST') return null;
  const request = parseRequest(bytes);
  const expected = request?.op === 'thumbnail' ? '/remote/1/asset' : '/remote/1/browse';
  if (!request || target !== expected) return null;
  routed.add(request);
  return request;
}

const kinds = new Set(['folder', 'collection', 'album', 'track', 'book', 'podcast', 'episode', 'artist', 'playlist']);

// Display text is never a destination or markup. The engine must separately
// enforce the approved source-field projection; syntax cannot prove provenance.
function label(value) {
  return text(value, 256) && !/(?:[a-z][a-z0-9+.\-]*:\/\/|www\.|data:|javascript:|file:|mailto:)/iu.test(value);
}

export function parsePage(bytes, request) {
  if (!['list', 'search', 'detail'].includes(request?.op)) return null;
  return parse(bytes, MAX_BODY, ({ v, rows, next }) => {
    if (v !== 1 || !Array.isArray(rows) || rows.length > 32 ||
        !(next === null || id(next, 'cursor')) || (next && (!rows.length || next === request.cursor))) return null;
    if (request.op === 'detail' && (rows.length !== 1 || rows[0].item !== request.item || next !== null)) return null;
    const seen = new Set();
    const clean = [];
    for (const { item, kind, title, subtitle, art } of rows) {
      if (!id(item, 'item') || seen.has(item) || !kinds.has(kind) || !label(title) ||
          !(subtitle === null || label(subtitle)) || !(art === null || id(art, 'art'))) return null;
      seen.add(item);
      clean.push(Object.freeze({ item, kind, title, subtitle, art }));
    }
    return { v, rows: Object.freeze(clean), next };
  });
}

// These bytes are not an unkeyed cache index. The HMAC input includes the
// search term, so do not persist or log it. Require a tenant-private index key.
export async function indexFor(key, scope, request) {
  if (key.algorithm.name !== 'HMAC' || key.algorithm.hash.name !== 'SHA-256' ||
      key.algorithm.length < 256 || key.extractable) throw new Error('Invalid index key');
  const input = encoder.encode(JSON.stringify(['remote-browse/1', scope, request]));
  const mac = new Uint8Array(await crypto.subtle.sign('HMAC', key, input));
  return Array.from(mac, b => b.toString(16).padStart(2, '0')).join('');
}

// Only compare positive engine confirmations against a locally issued challenge.
// Denial, timeout, malformed replies and transport failures all fail closed.
export function confirms(bytes, challenge) {
  return parse(bytes, 1024, ({ v, nonce, connection, index, phase, digest, expiresAt, allowed }) => {
    if (v !== 1 || allowed !== true || nonce !== challenge.nonce || connection !== challenge.connection ||
        index !== challenge.index || phase !== challenge.phase || expiresAt !== challenge.expiresAt ||
        typeof digest !== 'string' || !/^[0-9a-f]{64}$/.test(digest) ||
        (challenge.digest !== null && challenge.digest !== digest)) return null;
    return { v, nonce, connection, index, phase, digest, expiresAt, allowed };
  });
}
