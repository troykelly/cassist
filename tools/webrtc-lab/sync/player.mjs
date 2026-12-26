// SPDX-License-Identifier: Apache-2.0
// Plays numbered frames at their time. Without a browser in it, so that it can be tested alone.
const SIZE = 1 << 17;   // 2.7 seconds
const WINDOW = 100;     // Packets, 2 seconds
const ENOUGH = 5;       // Packets, before it believes that all come too late
const MARGIN = 960;     // Frames, 20 ms
const LIMIT = 240;      // Frames, 5 ms: beyond it, it is out of sync anyway
const FADE = 240;       // Frames
const JUMPS = 3;        // In a minute. More of them would be worse than being off.
const MINUTE = 60 * 48000;

const middle = values => values.toSorted((a, b) => a - b)[values.length >> 1];

// Where the output is, from what the browser says about it, read about every 0.1 s. The middle of the last
// readings counts: of 5 s if they are quiet, of up to 20 s if they are noisy, as they are with a large buffer.
// After an alarm the old value stays until there are as many new readings. A false alarm must not move
// the sound, and a few readings of a noisy output would.
export class Target {
  constructor() { this.readings = []; this.held = null; }
  read(value) {
    this.readings.push(value);
    if (this.readings.length > 200) this.readings.shift();
  }
  // What was read before is void.
  doubt() {
    this.held = this.value();
    this.readings = [];
  }
  value() {
    if (this.readings.length < 10) return this.held;
    const all = middle(this.readings), usual = middle(this.readings.map(one => Math.abs(one - all)));
    // Twice the noise needs four times the readings.
    const enough = Math.max(50, Math.min(200, Math.round(1.7 * usual * usual)));
    if (this.held !== null && this.readings.length < enough) return this.held;
    this.held = null;
    return middle(this.readings.slice(-enough));
  }
}

// What a listener is told. The worse word comes at once, the better one only after 10 s.
export class Said {
  constructor() { this.bad = -Infinity; }
  now(ms, isSure) {
    if (!isSure) this.bad = ms;
    return isSure && ms - this.bad > 10_000;
  }
}

// Whether the output was held up: its own count then falls back against the clock of the computer. One
// reading is up to 25 ms off, so the middle of the last second is compared with that of the 4 s before.
export class Watch {
  constructor() { this.readings = []; this.since = null; this.usual = []; }
  // Both in ms, read together about every 0.1 s. True once for each stall. What was measured before it is void.
  read(now, played) {
    this.readings.push([now, now - played]);
    this.readings = this.readings.filter(([at]) => at > now - 5000);
    const part = is => this.readings.filter(([at]) => is(at)).map(([, value]) => value);
    const late = part(at => at > now - 1000), before = part(at => at <= now - 1000);
    if (late.length < 5 || before.length < 20) { this.since = null; return false; }
    const off = middle(late) - middle(before);
    // A larger buffer is noisier. What was usual in the last 30 s sets the limit, so in the first 8 s or so
    // no stall can be told from noise.
    const limit = this.usual.length < 50 ? Infinity : Math.max(8, 3 * middle(this.usual));
    const side = Math.abs(off) > limit ? Math.sign(off) : 0;
    this.usual.push(Math.abs(off));
    if (this.usual.length > 300) this.usual.shift();
    if (!side) { this.since = null; return false; }
    if (this.since?.side !== side) this.since = {side, at: now};
    if (now - this.since.at < 1000) return false;
    this.readings = this.readings.filter(([at]) => at > now - 1000);
    this.since = null;
    return true;
  }
}

export class Player {
  constructor() {
    this.ring = [new Float32Array(SIZE), new Float32Array(SIZE)];
    this.numbers = new Float64Array(SIZE).fill(-1);
    this.position = null; this.speed = 1;
    this.jumps = 0; this.missing = 0; this.worst = 0;
    this.now = 0; this.delay = 0; this.comings = [];
    this.fade = null; this.jumped = []; this.inSync = true;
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
    if (this.fade) { this.inSync = false; return; }
    const error = wanted - this.position;
    this.worst = Math.max(this.worst, Math.abs(error));
    const isOff = Math.abs(error) > LIMIT;
    this.jumped = this.jumped.filter(at => at > now - MINUTE);
    this.inSync = !this.delay && !isOff;
    if (isOff && this.jumped.length < JUMPS) {
      this.fade = {done: 0, by: error};
      this.jumped.push(now); this.jumps++; this.speed = 1;
    }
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
        const loud = this.fade ? Math.abs(1 - this.fade.done / FADE) : 1;
        left[i] = loud * (this.ring[0][a] * (1 - part) + this.ring[0][b] * part);
        right[i] = loud * (this.ring[1][a] * (1 - part) + this.ring[1][b] * part);
      } else this.missing++;
      this.position += this.speed;
      if (!this.fade) continue;
      this.fade.done++;
      if (this.fade.done === FADE) this.position += this.fade.by;
      if (this.fade.done === 2 * FADE) this.fade = null;
    }
  }
}
