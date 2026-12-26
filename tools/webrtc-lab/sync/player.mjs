// SPDX-License-Identifier: Apache-2.0
// Plays numbered frames at their time. Without a browser in it, so that it can be tested alone.
const SIZE = 1 << 17;   // 2.7 seconds
const WINDOW = 100;     // Packets, 2 seconds
const ENOUGH = 5;       // Packets, before it believes that all come too late
const MARGIN = 960;     // Frames, 20 ms

export class Player {
  constructor() {
    this.ring = [new Float32Array(SIZE), new Float32Array(SIZE)];
    this.numbers = new Float64Array(SIZE).fill(-1);
    this.position = null; this.speed = 1;
    this.jumps = 0; this.missing = 0; this.worst = 0;
    this.now = 0; this.delay = 0; this.comings = [];
  }
  // 0 is in sync. Otherwise it plays so much too late, as the sound comes too late for its time: whoever
  // shows this player must say that it cannot play in sync.
  get behindMs() { return this.delay / 48; }
  // Silence would be worse than sound that is late. So if most packets come after their time, all is
  // played later, by the same amount until that is not needed any more. A few late ones are just lost.
  judge(frame) {
    if (!this.aim) return;
    this.comings.push(this.aim.frame + (this.now - this.aim.at) - frame);
    if (this.comings.length > WINDOW) this.comings.shift();
    const latest = this.comings.slice(-ENOUGH);
    if (latest.length === ENOUGH && latest.every(late => late > this.delay)) this.delay = Math.max(...latest) + MARGIN;
    else if (this.delay && this.comings.length === WINDOW && this.comings.every(late => late < -MARGIN)) this.delay = 0;
  }
  store({frame, planes}) {
    this.judge(frame);
    for (let i = 0; i < planes[0].length; i++) {
      const at = (frame + i) % SIZE;
      this.ring[0][at] = planes[0][i]; this.ring[1][at] = planes[1][i]; this.numbers[at] = frame + i;
    }
  }
  // Which frame of the stream the next one of the context should be, and how fast to get there.
  steer(now, length) {
    if (!this.aim) return;
    const wanted = this.aim.frame + (now - this.aim.at) - this.delay;
    if (this.position === null) this.position = wanted;
    const error = wanted - this.position;
    this.worst = Math.max(this.worst, Math.abs(error));
    if (Math.abs(error) > 240) { this.position = wanted; this.jumps++; }
    // Half of an error is gone after about 1.4 s, and never faster than 0.1 %.
    else this.speed = 1 + Math.max(-0.001, Math.min(0.001, error / 96000));
  }
  // `now` is the number of the first of these frames in the context.
  play(now, left, right) {
    this.now = now;
    this.steer(now, left.length);
    if (this.position === null) return;
    for (let i = 0; i < left.length; i++) {
      const whole = Math.floor(this.position), part = this.position - whole;
      const a = ((whole % SIZE) + SIZE) % SIZE, b = (a + 1) % SIZE;
      if (this.numbers[a] === whole && this.numbers[b] === whole + 1) {
        left[i] = this.ring[0][a] * (1 - part) + this.ring[0][b] * part;
        right[i] = this.ring[1][a] * (1 - part) + this.ring[1][b] * part;
      } else this.missing++;
      this.position += this.speed;
    }
  }
}
