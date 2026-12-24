// SPDX-License-Identifier: Apache-2.0
'use strict';
const SIZE = 1 << 17;   // 2.7 seconds
const CHIRP = 960;
const shape = Float32Array.from({length: CHIRP}, (_, i) => {
  const t = i / 48000;
  return Math.sin(2 * Math.PI * (500 * t + 7500 / 0.02 * t * t / 2)) * Math.sin(Math.PI * i / CHIRP);
});

class Player extends AudioWorkletProcessor {
  constructor({processorOptions}) {
    super();
    Object.assign(this, processorOptions);
    this.ring = [new Float32Array(SIZE), new Float32Array(SIZE)];
    this.numbers = new Float64Array(SIZE).fill(-1);
    this.position = null; this.speed = 1;
    this.jumps = 0; this.missing = 0; this.worst = 0;
    this.heard = new Float32Array(48000 + CHIRP); this.filled = 0; this.heardFrom = 0;
    this.port.onmessage = ({data}) => {
      if (data.port) data.port.onmessage = ({data}) => this.store(data);
      if ('at' in data) this.aim = data;
      if (data.done) this.port.postMessage({state: {jumps: this.jumps, missing: this.missing, worst: this.worst, speed: this.speed}});
    };
  }
  store({frame, planes}) {
    for (let i = 0; i < planes[0].length; i++) {
      const at = (frame + i) % SIZE;
      this.ring[0][at] = planes[0][i]; this.ring[1][at] = planes[1][i]; this.numbers[at] = frame + i;
    }
  }
  // Which frame of the stream the next one of the context should be, and how fast to get there.
  steer(length) {
    if (!this.aim) return;
    const wanted = this.aim.frame + (currentFrame - this.aim.at);
    if (this.position === null) this.position = wanted;
    const error = wanted - this.position;
    this.worst = Math.max(this.worst, Math.abs(error));
    if (Math.abs(error) > 240) { this.position = wanted; this.jumps++; }
    // Half of an error is gone after about 1.4 s, and never faster than 0.1 %.
    else this.speed = 1 + Math.max(-0.001, Math.min(0.001, error * length / 96000 / length));
  }
  process(inputs, [output]) {
    const [left, right = left] = output;
    if (this.way === 'own') {
      this.steer(left.length);
      if (this.position !== null) for (let i = 0; i < left.length; i++) {
        const whole = Math.floor(this.position), part = this.position - whole;
        const a = ((whole % SIZE) + SIZE) % SIZE, b = (a + 1) % SIZE;
        if (this.numbers[a] === whole && this.numbers[b] === whole + 1) {
          left[i] = this.ring[0][a] * (1 - part) + this.ring[0][b] * part;
          right[i] = this.ring[1][a] * (1 - part) + this.ring[1][b] * part;
        } else this.missing++;
        this.position += this.speed;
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
    if (best[0] > 10) this.port.postMessage({chirp: [this.heardFrom + best[1], best[0], (this.position ?? 0) - (currentFrame + sound.length - this.heardFrom - best[1])]});
    this.heard.copyWithin(0, 48000); this.filled = CHIRP; this.heardFrom += 48000;
  }
}
registerProcessor('player', Player);
