// SPDX-License-Identifier: Apache-2.0
import {Player as Playing} from './player.mjs';
const CHIRP = 960;
const shape = Float32Array.from({length: CHIRP}, (_, i) => {
  const t = i / 48000;
  return Math.sin(2 * Math.PI * (500 * t + 7500 / 0.02 * t * t / 2)) * Math.sin(Math.PI * i / CHIRP);
});

class Player extends AudioWorkletProcessor {
  constructor({processorOptions}) {
    super();
    Object.assign(this, processorOptions);
    this.playing = new Playing(); this.told = 'true 0';
    this.heard = new Float32Array(48000 + CHIRP); this.filled = 0; this.heardFrom = 0;
    this.port.onmessage = ({data}) => {
      if (data.port) data.port.onmessage = ({data}) => this.playing.store(data);
      if ('at' in data) this.playing.aim = data;
      const {jumps, missing, worst, speed, behindMs} = this.playing;
      if (data.done) this.port.postMessage({state: {jumps, missing, worst, speed, behindMs}});
    };
  }
  process(inputs, [output]) {
    const [left, right = left] = output;
    if (this.way === 'own') {
      this.playing.play(currentFrame, left, right);
      const told = `${this.playing.inSync} ${this.playing.delay}`;
      if (told !== this.told) {
        this.told = told;
        this.port.postMessage({inSync: this.playing.inSync, behind: this.playing.behindMs});
      }
    } else if (inputs[0].length) {
      left.set(inputs[0][0]); right.set(inputs[0][1] ?? inputs[0][0]);
    }
    if (this.listens) this.listen(left);
    return true;
  }
  // The place of the best match in each second, as a frame of the context.
  listen(sound) {
    if (!this.filled) this.heardFrom = currentFrame;
    const room = Math.min(sound.length, this.heard.length - this.filled);
    this.heard.set(sound.subarray(0, room), this.filled);
    this.filled += room;
    if (this.filled < this.heard.length) return;
    // Every 4th place first, then around the best one: the lowest tone has 96 frames a turn.
    let best = [0, 0];
    const match = at => { let sum = 0; for (let i = 0; i < CHIRP; i++) sum += this.heard[at + i] * shape[i]; return sum; };
    let peak = 0, about = 0;
    for (let i = 0; i < 48000; i++) { const v = Math.abs(this.heard[i]); if (v > peak) { peak = v; about = i; } }
    for (let at = Math.max(0, about - 1000); at < Math.min(48000, about + 200); at++) { const m = match(at); if (m > best[0]) best = [m, at]; }
    if (best[0] > 10) this.port.postMessage({chirp: [this.heardFrom + best[1], best[0], (this.playing.position ?? 0) - (currentFrame + sound.length - this.heardFrom - best[1])]});
    this.heard.copyWithin(0, 48000); this.filled = CHIRP; this.heardFrom += 48000;
  }
}
registerProcessor('player', Player);
