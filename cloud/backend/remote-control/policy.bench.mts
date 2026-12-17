// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import { cpus } from 'node:os';
import { MAX_COMMAND_BYTES, parseCommand } from './policy.ts';

const command = new TextEncoder().encode(JSON.stringify({
  v: 1, control: `control_${'a'.repeat(32)}`, seq: Number.MAX_SAFE_INTEGER,
  expiresAt: Number.MAX_SAFE_INTEGER, action: 'select-session-source',
  target: `session_${'b'.repeat(32)}`, source: `source_${'c'.repeat(32)}`,
}));
const tooLarge = new Uint8Array(MAX_COMMAND_BYTES + 1);
const samples = 200_000;
const warmup = 20_000;

function run(label: string, bytes: Uint8Array, accepted: boolean) {
  function parseMany(count: number) {
    let hits = 0;
    for (let i = 0; i < count; i++) if (parseCommand(bytes)) hits++;
    return hits;
  }
  assert.equal(parseMany(warmup), accepted ? warmup : 0);
  const start = process.hrtime.bigint();
  const cpuStart = process.cpuUsage();
  const hits = parseMany(samples);
  const cpu = process.cpuUsage(cpuStart);
  const wall = Number(process.hrtime.bigint() - start);
  assert.equal(hits, accepted ? samples : 0);
  console.log(`${label}: ${bytes.byteLength} bytes; ${(wall / samples).toFixed(1)} ns/op wall; ${((cpu.user + cpu.system) * 1000 / samples).toFixed(1)} ns/op CPU`);
}

console.log(`Node ${process.version} / ${process.platform} ${process.arch} / ${cpus()[0]?.model}; ${samples} calls, after ${warmup} warmup calls per case`);
run('canonical selection', command, true);
run('bounded early rejection', tooLarge, false);
