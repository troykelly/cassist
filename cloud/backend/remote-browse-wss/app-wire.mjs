import operations from '../../../api/app-wire/operations.json' with { type: 'json' };

const encoder = new TextEncoder();
const scratch = new Uint8Array(68 * 1024);
const scratchByLimit = new Map([[4096, scratch.subarray(0, 4096)], [8192, scratch.subarray(0, 8192)], [scratch.length, scratch]]);
const ws = /[ \t\r\n]*/y;
const number = /-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/y;
const token = /"(?:[^"\\\u0000-\u001f]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*"/y;
export function utf8Fits(s, max) {
  if (typeof s !== 'string' || s.length > max) return false;
  const buffer = scratchByLimit.get(max);
  if (!buffer) return encoder.encode(s).length <= max;
  const { read, written } = encoder.encodeInto(s, buffer);
  buffer.fill(0, 0, written); // Never leave a protected payload in shared scratch.
  return read === s.length;
}
const decimal = (raw, max) => /^[1-9][0-9]*$/.test(raw) && Number(raw) <= max;

// Walk the bounded text once before interpreting any envelope. Remember raw
// top-level spans so numeric spelling and the body byte budget cannot be lost
// to JSON.parse. All object keys are compared after escape decoding.
function inspect(text) {
  let i = 0;
  let nodes = 0;
  const spans = new Map();
  const skip = () => { ws.lastIndex = i; ws.exec(text); i = ws.lastIndex; };
  const take = (c) => { if (text[i++] !== c) throw Error('syntax'); };
  const string = () => {
    token.lastIndex = i;
    const m = token.exec(text);
    if (!m) throw Error('string');
    i = token.lastIndex;
    const s = JSON.parse(m[0]);
    if (!s.isWellFormed()) throw Error('surrogate');
    return s;
  };
  const value = (depth) => {
    if (depth > 32 || ++nodes > 4096) throw Error('bounds');
    skip();
    switch (text[i]) {
      case '{': {
        i++; skip();
        if (text[i] === '}') { i++; break; }
        const keys = new Set();
        do {
          skip();
          const k = string();
          if (keys.has(k)) throw Error('duplicate');
          keys.add(k);
          skip(); take(':'); skip();
          const start = i;
          value(depth + 1);
          if (depth === 1) spans.set(k, [start, i]);
          skip();
          if (text[i] === '}') { i++; break; }
          take(',');
        } while (true);
        break;
      }
      case '[':
        i++; skip();
        if (text[i] === ']') { i++; break; }
        do { value(depth + 1); skip(); if (text[i] === ']') { i++; break; } take(','); } while (true);
        break;
      case '"': string(); break;
      default: {
        const literal = ['true', 'false', 'null'].find((v) => text.startsWith(v, i));
        if (literal) { i += literal.length; break; }
        number.lastIndex = i;
        const m = number.exec(text);
        if (!m || !Number.isFinite(Number(m[0]))) throw Error('number');
        i = number.lastIndex;
      }
    }
  };
  skip();
  if (text[i] !== '{') throw Error('envelope');
  value(1); skip();
  if (i !== text.length) throw Error('suffix');
  return (key) => spans.has(key) ? text.slice(...spans.get(key)) : undefined;
}

export function decodeApp(text) {
  const raw = inspect(text);
  const m = JSON.parse(text);
  if (!decimal(raw('id'), 0xffffffff)) return null;
  const keys = Object.keys(m).length;
  if (m.type === 'cancel') return keys === 2 ? { type: 'cancel', id: m.id } : null;
  if (m.type !== 'request') return null;
  const invalid = () => ({ type: 'request', id: m.id, timeoutMs: 5000, error: 'invalid_request' });
  if (keys !== 5 || !decimal(raw('timeoutMs'), 5000) || typeof m.op !== 'string' ||
      !/^[a-z][a-z0-9.]{0,63}(?![\s\S])/.test(m.op) || !m.body || typeof m.body !== 'object' ||
      Array.isArray(m.body) || !utf8Fits(raw('body'), 4096)) return invalid();
  if (m.op === 'engine.capabilities' && Object.keys(m.body).length !== 0) return invalid();
  const error = m.op === 'engine.capabilities' ? undefined :
    Object.hasOwn(operations, m.op) ? 'capability_unsupported' : 'unsupported_operation';
  return { type: 'request', id: m.id, timeoutMs: m.timeoutMs, op: m.op, error };
}

export function encodeHello(peer, maxInFlight) {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  const connectionId = btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
  return JSON.stringify({ type: 'hello', version: 1, engineInstance: peer.instance, connectionId, binding: 'remote_attested', maxInFlight });
}

export const encodeError = (id, code) => JSON.stringify({ type: 'error', id, code });

const idPattern = /^[A-Za-z0-9_-]{1,64}(?![\s\S])/;
const featureState = /^[a-z][a-z0-9_]{0,63}(?![\s\S])/;
const boundedIds = (list, max) => Array.isArray(list) && list.length <= max &&
  list.every((x) => typeof x === 'string' && idPattern.test(x)) && new Set(list).size === list.length;
const boundedInt = (n, max) => Number.isInteger(n) && n >= 1 && n <= max;
const readFeatures = ['sessionControl', 'queueEditing', 'seek', 'presentationEvidence', 'graphEditing',
  'providerLibrary', 'libraryFacets', 'libraryLiveBrowse'];

// Rebuild the one supported result. No unknown engine response fields or
// unsupported capability claims escape this capability-only relay.
export function encodeCapabilities(id, instance, reply) {
  const b = reply.body;
  if (!b || b.engineInstance !== instance || b.permission !== 'read' ||
      !b.features || typeof b.features !== 'object' || Array.isArray(b.features) ||
      Object.keys(b.features).length > 32 || !readFeatures.slice(0, 5).every((k) => Object.hasOwn(b.features, k)) ||
      !Object.values(b.features).every((v) => typeof v === 'string' && featureState.test(v)) ||
      !boundedIds(b.targetSetIds, 32) || !boundedIds(b.graphIds, 16) ||
      !boundedInt(b.maxSessions, 32) || !boundedInt(b.maxQueueEntries, 128)) return null;
  const features = Object.fromEntries(readFeatures.map((k) => [k, 'unsupported']));
  return JSON.stringify({ type: 'result', id, body: { engineInstance: instance, permission: 'read', features,
    targetSetIds: [], maxSessions: b.maxSessions, maxQueueEntries: b.maxQueueEntries, graphIds: [] } });
}
