// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Offline only. Keep the synthetic fixture generator alongside this harness.
import { createHash } from 'node:crypto';
import { parseRoute } from './protocol.mjs';
import { openLookup } from './gate.mjs';
import { maxRaster, largeBody } from './png-fixtures.mjs';

const wire = obj => new TextEncoder().encode(JSON.stringify(obj));
const ref = (k, n = 1) => `${k}_${n.toString(16).padStart(32, '0')}`;
const makeKey = () => crypto.subtle.generateKey({ name: 'HMAC', hash: 'SHA-256', length: 256 }, false, ['sign', 'verify']);
const indexKey = await makeKey(), descriptorKey = await makeKey();
const now = 1000000;
const generations = ['environment', 'tenant', 'viewer', 'device', 'session', 'engine',
  'registration', 'connection', 'membership', 'entitlement', 'account', 'library',
  'role', 'permission', 'rights', 'revision', 'key'];
const flags = ['authenticated', 'deviceApproved', 'registered', 'connected', 'paid',
  'member', 'canBrowse', 'enabled', 'visible', 'cleared', 'withinQuota', 'canViewImage'];
const library = ref('library'), item = ref('item'), art = ref('art');
const row = { item, kind: 'book', title: 'T'.repeat(256), subtitle: 'S'.repeat(256), art };
const rows = Array.from({ length: 32 }, (_, n) => ({ ...row, item: ref('item', n + 1) }));
for (const [request, body] of [
  [{ v: 1, op: 'list', library, item: null, cursor: null }, wire({ v: 1, rows, next: null })],
  [{ v: 1, op: 'thumbnail', library, item, art }, maxRaster()],
  [{ v: 1, op: 'thumbnail', library, item, art }, largeBody()],
]) {
  const state = { ...Object.fromEntries(generations.map(k => [k, ref(k)])),
    ...Object.fromEntries(flags.map(k => [k, true])), validUntil: now + 60000,
    operation: request.op, item: request.item, art: request.art ?? null, cursor: null, query: null };
  const input = wire(request);
  const target = request.art ? '/remote/1/asset' : '/remote/1/browse';
  const digest = createHash('sha256').update(body).digest('hex');
  const read = () => ({ snapshot: state, when: now });
  async function run(record) {
    const parsed = parseRoute('POST', target, input);
    if (!parsed) throw new Error('route rejected');
    const lookup = await openLookup(parsed, state, indexKey, now);
    const gate = await lookup.start(record, state, now, descriptorKey);
    let published;
    for (const phase of record ? ['decrypt', 'release'] : ['fill', 'publish', 'release']) {
      const { v, nonce, connection, index, expiresAt } = gate.challenge(state, now);
      const reply = wire({ v, nonce, connection, index, phase, digest, expiresAt, allowed: true });
      const incoming = phase === 'fill' || (record && phase === 'release');
      if (!await gate.accept(reply, connection, read, incoming ? body : undefined,
        (step, bytes, snapshot, descriptor) => {
          if (step === 'publish') published = descriptor;
          return step !== 'release' || bytes.byteLength === body.byteLength;
        })) throw new Error('decision failed');
    }
    return published;
  }
  const descriptor = await run(null);
  if (!descriptor) throw new Error('missing descriptor');
  for (const record of [null, descriptor]) {
    const cpu = [], elapsed = [];
    for (let batch = 0; batch <= 7; batch++) {
      const start = performance.now(), usage = process.cpuUsage();
      for (let i = 0; i < 100; i++) await run(record);
      const { user, system } = process.cpuUsage(usage);
      if (!batch) continue;
      cpu.push((user + system) / 100);
      elapsed.push((performance.now() - start) * 10);
    }
    const median = a => Math.round(a.sort((x, y) => x - y)[3]);
    console.log(request.op, body.length, record ? 'hit' : 'cold', { cpuUs: median(cpu), wallUs: median(elapsed) });
  }
}
