// SPDX-License-Identifier: Apache-2.0
import assert from 'node:assert/strict';
import test from 'node:test';
import {Player, Said, Target, Watch} from './player.mjs';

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

// A tone, so that a hard cut shows as a step between two frames.
function tone(player, from, to) {
  for (let frame = from; frame < to; frame += PACKET)
    player.store({frame, planes: [0, 1].map(() => Float32Array.from({length: PACKET}, (_, i) => Math.sin((frame + i) / 40)))});
}
function heard(player, from, to) {
  const all = [];
  for (let now = from; now < to; now += BLOCK) {
    const left = new Float32Array(BLOCK);
    player.play(now, left, new Float32Array(BLOCK));
    all.push(...left);
  }
  return all;
}
const steepest = sound => sound.slice(1).reduce((most, one, i) => Math.max(most, Math.abs(one - sound[i])), 0);

test('jumps with a fade when it is more than 5 ms off, and is then in its place', () => {
  const player = new Player();
  tone(player, 0, 2 * RATE);
  player.aim = {at: 0, frame: 0};
  heard(player, 0, 100 * BLOCK);
  player.aim = {at: 0, frame: 13 * 48};
  const sound = heard(player, 100 * BLOCK, 200 * BLOCK);
  assert.equal(player.jumps, 1);
  assert.ok(steepest(sound) < 0.035, `${steepest(sound)}`);   // The tone itself has 0.025.
  assert.ok(Math.abs(player.position - (200 * BLOCK + 13 * 48)) < 1);
  assert.ok(sound.slice(-2000).some(one => Math.abs(one) > 0.95));
});

test('corrects slowly what is less than 5 ms off', () => {
  const player = new Player();
  tone(player, 0, 2 * RATE);
  player.aim = {at: 0, frame: 0};
  heard(player, 0, 100 * BLOCK);
  player.aim = {at: 0, frame: 4 * 48};
  heard(player, 100 * BLOCK, 200 * BLOCK);
  assert.equal(player.jumps, 0);
  assert.ok(player.speed > 1 && player.speed <= 1.001);
});

test('jumps at most three times in a minute, and then says that it is not in sync', () => {
  const player = new Player();
  for (let second = 0; second < 70; second++) {
    player.aim = {at: second * RATE, frame: second * RATE + (second % 2) * 480};
    heard(player, second * RATE, second * RATE + RATE - RATE % BLOCK);
    if (second === 20) { assert.equal(player.jumps, 3); assert.equal(player.inSync, false); }
  }
  assert.ok(player.jumps <= 6);
});

// `now` and `currentTime`, in ms, read every 0.1 s.
function stalls(stall, noise = () => 0) {
  const watch = new Watch(), seen = [];
  for (let i = 0; i < 600; i++) {
    const now = i * 100;
    if (watch.read(now, now - 50 - (i > 300 ? stall : 0) + noise(i))) seen.push(now);
  }
  return seen;
}
test('sees a stall of the output of 13 ms within 2 s, and only once', () => {
  const seen = stalls(13, i => 15 * Math.sin(i * 2.4));
  assert.equal(seen.length, 1, `${seen}`);
  assert.ok(seen[0] > 30_000 && seen[0] <= 32_000, `${seen}`);
});
test('takes noise and drift for no stall', () => {
  assert.deepEqual(stalls(0, i => 15 * Math.sin(i * 2.4)), []);
  assert.deepEqual(stalls(0, i => i * 0.01), []);
});
test('takes the larger noise of a larger buffer for no stall, and still sees a large one', () => {
  // Slow enough that a whole second lies on one side.
  const noise = i => 25 * Math.sin(i * 0.25);
  assert.deepEqual(stalls(0, noise), []);
  assert.equal(stalls(120, noise).length, 1);
});

// Readings of the output time, `noise` ms to both sides, every 0.1 s. An alarm comes at 20 s.
function targets(noise, stall) {
  const target = new Target(), given = [];
  for (let i = 0; i < 500; i++) {
    if (i === 200) target.doubt();
    target.read((i >= 195 ? stall : 0) + noise * Math.sin(i * 0.45));
    given.push(target.value());
  }
  return given;
}
test('a false alarm moves the target by less than 5 ms, also with a noisy output', () => {
  for (const noise of [10, 20, 40]) {
    const given = targets(noise, 0);
    const before = given[199];
    assert.ok(given.slice(200).every(one => Math.abs(one - before) < 5), `${noise}`);
  }
});
test('after a real stall the target is right, within 6 s if the output is quiet, and 21 s if it is not', () => {
  for (const [noise, seconds] of [[5, 6], [10, 21], [20, 21], [40, 21]]) {
    const given = targets(noise, 30);
    assert.ok(given.slice(200 + seconds * 10).every(one => Math.abs(one - 30) < 5), `${noise}`);
    assert.ok(given.slice(200 + seconds * 10).length > 50 || seconds === 21);
  }
});
test('gives no target before there are enough readings', () => {
  const target = new Target();
  for (let i = 0; i < 9; i++) { target.read(1); assert.equal(target.value(), null); }
  target.read(1);
  assert.equal(target.value(), 1);
});

test('says "not in sync" at once, and "in sync" only after 10 s without a doubt', () => {
  const said = new Said(), given = [];
  // A doubt from 5 to 8 s and once more at 12 s.
  for (let ms = 0; ms < 30_000; ms += 100) given.push([ms, said.now(ms, !(ms >= 5000 && ms < 8000) && ms !== 12_000)]);
  const at = ms => given.find(([time]) => time === ms)[1];
  assert.equal(at(0), true);
  assert.equal(at(4900), true);
  assert.equal(at(5000), false);
  assert.equal(at(17_900), false);
  assert.equal(at(21_900), false);
  assert.equal(at(22_100), true);
});
