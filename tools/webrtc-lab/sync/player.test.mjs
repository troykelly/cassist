// SPDX-License-Identifier: Apache-2.0
import assert from 'node:assert/strict';
import test from 'node:test';
import {Player} from './player.mjs';

const RATE = 48000, PACKET = 960, BLOCK = 128;

// Packets leave `lead` ms before their time, and the output plays what it gets `output` ms later.
// Sound is 1 everywhere, so what was played is easy to count. Gives the share that was sound in each second.
function run({lead, output, seconds, comes = () => true, player = new Player()}) {
  const shares = [], behind = [];
  let next = 0, heard = 0;
  for (let now = 0; now < seconds * RATE; now += BLOCK) {
    const outputNow = typeof output === 'function' ? output(now / RATE) : output;
    while (next * PACKET - lead * 48 <= now) {
      if (comes(next)) player.store({frame: next * PACKET, planes: [0, 1].map(() => new Float32Array(PACKET).fill(1))});
      next++;
    }
    if (now % 4800 < BLOCK) player.aim = {at: now, frame: now + outputNow * 48};
    const left = new Float32Array(BLOCK), right = new Float32Array(BLOCK);
    player.play(now, left, right);
    heard += left.reduce((sum, one) => sum + (one > 0.5), 0);
    if (Math.floor((now + BLOCK) / RATE) > Math.floor(now / RATE)) {
      shares.push(heard / RATE); heard = 0; behind.push(player.behindMs);
    }
  }
  return {shares, behind, player};
}

test('plays in sync when the lead is longer than the output', () => {
  const {shares, behind, player} = run({lead: 200, output: 100, seconds: 10});
  assert.ok(shares.slice(1).every(share => share > 0.999), `${shares}`);
  assert.ok(behind.every(one => one === 0));
  assert.equal(player.jumps, 0);
});

test('is never silent when the output takes longer than the lead, and says how late it is', () => {
  // As measured with a buffer of 80 ms.
  const {shares, behind} = run({lead: 200, output: 440, seconds: 10});
  assert.ok(shares.slice(1).every(share => share > 0.999), `${shares}`);
  assert.ok(behind.slice(1).every(one => one > 240 && one < 340), `${behind}`);
});

test('comes back in sync when the output is fast enough again', () => {
  const {shares, behind} = run({lead: 200, output: at => (at < 5 ? 440 : 100), seconds: 20});
  assert.ok(behind[4] > 240);
  assert.equal(behind.at(-1), 0);
  assert.ok(shares.slice(-3).every(share => share > 0.999));
});

test('stays in sync when single packets are lost', () => {
  const {behind} = run({lead: 200, output: 100, seconds: 10, comes: number => number % 10 !== 3});
  assert.ok(behind.every(one => one === 0));
});

test('does not call itself late when nothing comes any more', () => {
  const {behind} = run({lead: 200, output: 100, seconds: 10, comes: number => number < 200});
  assert.ok(behind.every(one => one === 0));
});
