#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Plays a chirp every second through the same sound server, without a browser, and writes down when that
server says each frame is heard. So its own mistakes can be told from those of the browser.

    reference.py FOLDER
"""
import array, json, math, os, pathlib, re, signal, subprocess, sys, threading, time

second = [0] * 48000
for i in range(960):
    t = i / 48000
    second[i] = round(16000 * math.sin(math.tau * (500 * t + 7500 / 0.02 * t * t / 2)) * math.sin(math.pi * i / 960))
block = array.array("h", (sample for one in second for sample in (one, one))).tobytes()
player = subprocess.Popen(["pacat", "--playback", "-v", "--latency-msec=100", "--rate=48000", "--format=s16le",
                           "--channels=2", "--channel-map=rear-left,rear-right", "--no-remix"],
                          stdin=subprocess.PIPE, stderr=subprocess.PIPE)
said, stopped = [], []
signal.signal(signal.SIGTERM, lambda *_: stopped.append(1))


def listen():
    rest = b""
    while more := os.read(player.stderr.fileno(), 4096):
        now = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        rest += more
        found = re.findall(rb"Time: ([\d.]+) sec; Latency: (-?\d+)", rest)
        if found:
            said.append([now, float(found[-1][0]), int(found[-1][1])])
            rest = b""


def feed():
    try:
        while not stopped:
            player.stdin.write(block)
    except (BrokenPipeError, ValueError):
        pass


for work in (listen, feed):
    threading.Thread(target=work, daemon=True).start()
while not stopped and player.poll() is None:
    time.sleep(0.2)
player.terminate()
player.wait(10)
(pathlib.Path(sys.argv[1]) / "reference.json").write_text(json.dumps(said))
os._exit(0)
