#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""A sound card that is not there: takes four channels out of a pipe sink of PulseAudio at exact times.

    card.py PIPE FOLDER [PPM]

Frame n was played at `start_ns` + n / `rate`, in raw time. `left.raw` and `right.raw` are of
the browser, one way of playing each, `reference.raw` is the third channel, with a known signal of another program (reference.py). A late reader
does not change the times, only an empty pipe does, and then the reference moves too.
PPM makes the card too fast, as every real one is by a bit.
STALL=SECONDS:MS lets it stand still once, so long after its start, as a real one does when it is held up.
"""
import array, fcntl, json, os, pathlib, signal, sys, time

raw = lambda: time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
NOMINAL = int(os.environ.get("CARD_RATE", "48000"))
BLOCK = NOMINAL // 1000  # frames, so what the pipe says about its filling is wrong by 1 ms at most


def witness(folder):
    """Only sleeps for 1 ms and does a little fixed work, to show when this computer holds programs up."""
    stopped, late, slow, wakes = [], [], [], 0
    signal.signal(signal.SIGTERM, lambda *_: stopped.append(1))
    while not stopped:
        asleep = raw()
        time.sleep(0.001)
        awake = raw()
        sum(range(1000))
        done = raw()
        wakes += 1
        if awake - asleep > 4e6:
            late.append([awake, (awake - asleep) / 1e6])
        if done - awake > 1e6:
            slow.append([done, (done - awake) / 1e6])
    (folder / "witness.json").write_text(json.dumps({"wakes": wakes, "late": late, "slow": slow}))
    os._exit(0)


def main():
    folder = pathlib.Path(sys.argv[2])
    beside = os.fork()
    if not beside:
        witness(folder)
    pipe = os.open(sys.argv[1], os.O_RDONLY | os.O_NONBLOCK)
    rate = NOMINAL * (1 + (float(sys.argv[3]) if len(sys.argv) > 3 else 0) / 1e6)
    fcntl.fcntl(pipe, 1031, 16384)  # F_SETPIPE_SZ, 43 ms
    stopped, late, empty, rest = [], [], [], b""
    signal.signal(signal.SIGTERM, lambda *_: stopped.append(1))
    start = raw()
    held_at, held_ms = map(float, os.environ.get("STALL", "0:0").split(":"))
    held = range(round(held_at * 1000), round(held_at * 1000) + round(held_ms))
    with open(folder / "left.raw", "wb") as left, open(folder / "right.raw", "wb") as right, open(folder / "reference.raw", "wb") as reference:
        block = 0
        while not stopped:
            due = start + block * BLOCK * 1e9 / rate
            ahead = due - raw()
            if ahead > 0:
                time.sleep(ahead / 1e9)
            behind = raw() - due
            if behind > 5e6:
                late.append([block, behind / 1e6])
            if block in held:
                sound_of_nothing = bytes(BLOCK * 2)
                for one in (left, right, reference):
                    one.write(sound_of_nothing)
                block += 1
                continue
            wanted = BLOCK * 8
            while len(rest) < wanted:
                try:
                    more = os.read(pipe, wanted - len(rest))
                except BlockingIOError:
                    more = b""
                if not more:
                    break
                rest += more
            if len(rest) < wanted:
                empty.append(block)
                rest += bytes(wanted - len(rest))
            samples, rest = array.array("h", rest), b""
            left.write(samples[::4].tobytes())
            right.write(samples[1::4].tobytes())
            reference.write(samples[2::4].tobytes())
            block += 1
    os.kill(beside, signal.SIGTERM)
    os.waitpid(beside, 0)
    (folder / "card.json").write_text(json.dumps({"start_ns": start, "rate": rate, "late": late, "empty": empty}))


main()
