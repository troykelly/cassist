#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Both directions of WebRTC between the engine and a program that is not ours.

    run.py chromium|chromium-loss|gstreamer|gstreamer-rsa|mediamtx TEST_PROGRAM FOLDER [SECONDS]

TEST_PROGRAM is the built `webrtc_lab` test of the engine. The folder gets every result.
For mediamtx, MEDIAMTX_ARCHIVE is its release for this kind of computer, as a .tar.gz.
All sound is made up, and nothing leaves this computer.
"""
import array
import http.server
import json
import math
import os
import pathlib
import random
import secrets
import select
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.parse

HERE = pathlib.Path(__file__).parent
RATE = 48_000


def level(samples, hertz):
    """Of one pitch, in dB below full scale. Goertzel over the whole length."""
    factor = 2 * math.cos(2 * math.pi * hertz / RATE)
    one = two = 0.0
    for sample in samples:
        one, two = sample + factor * one - two, one
    power = one * one + two * two - factor * one * two
    return round(10 * math.log10(max(power, 1e-20)) - 20 * math.log10(len(samples) / 2), 1)


def channels(path, pitches):
    """The levels of both pitches in one second of each channel, from the middle."""
    samples = array.array("f")
    samples.frombytes(path.read_bytes()[: path.stat().st_size // 8 * 8])
    frames = len(samples) // 2
    if frames < 2 * RATE:
        return {"frames": frames}
    start = (frames - RATE) // 2 * 2
    middle = samples[start:start + 2 * RATE]
    levels = [{str(pitch): level(middle[channel::2], pitch) for pitch in pitches} for channel in (0, 1)]
    return {"frames": frames, "left": levels[0], "right": levels[1]}


class Relay(threading.Thread):
    """Passes datagrams on between one peer and the engine, and loses some of the sound."""

    def __init__(self, engine, percent, bursts):
        super().__init__(daemon=True)
        self.engine, self.share, self.bursts = ("127.0.0.1", engine), percent / 100, bursts
        self.inside, self.outside = (socket.socket(socket.AF_INET, socket.SOCK_DGRAM) for _ in range(2))
        for one in (self.inside, self.outside):
            one.bind(("127.0.0.1", 0))
        self.port = self.outside.getsockname()[1]
        self.dice, self.lost, self.seen, self.taken = random.Random(1), False, 0, 0

    def takes(self, data):
        # RTP and not RTCP, STUN or DTLS.
        if not (128 <= data[0] < 192) or 64 <= data[1] & 127 <= 95:
            return False
        chance = self.share
        if self.bursts:
            chance = 0.8 if self.lost else self.share / 5 / (1 - self.share)
        self.lost = self.dice.random() < chance
        self.seen, self.taken = self.seen + 1, self.taken + self.lost
        return self.lost

    def run(self):
        peer = None
        while True:
            for ready in select.select([self.inside, self.outside], [], [])[0]:
                data, sender = ready.recvfrom(2048)
                if self.takes(data):
                    continue
                if ready is self.outside:
                    peer = sender
                    self.inside.sendto(data, self.engine)
                elif peer:
                    self.outside.sendto(data, peer)


def chromium_loss(settings, folder):
    """LOSS is a number of percent, with "b" after it for bursts."""
    loss = os.environ["LOSS"]
    ports = [int(settings[name].split(":")[2].split("/")[0]) for name in ("whip", "whep")]
    relays = [Relay(port, float(loss.rstrip("b")), loss.endswith("b")) for port in ports]
    for relay in relays:
        relay.start()
    done = chromium({**settings, "relays": {port: relay.port for port, relay in zip(ports, relays)}}, folder)
    (folder / "relay.json").write_text(json.dumps([[relay.seen, relay.taken] for relay in relays]))
    return done


def chromium(settings, folder):
    got = threading.Event()

    class Page(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.end_headers()
            self.wfile.write((HERE / "page.html").read_bytes())

        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            (folder / "chromium.json").write_bytes(body)
            self.send_response(204)
            self.end_headers()
            got.set()

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    profile = tempfile.mkdtemp(prefix="webrtc-lab-")
    url = f"http://127.0.0.1:{server.server_port}/#{urllib.parse.quote(json.dumps(settings))}"
    with open(folder / "chromium.log", "w") as log:
        browser = subprocess.Popen(
            ["nice", "-n", "19", "chromium", "--headless=new", f"--user-data-dir={profile}", "--no-first-run",
             "--disable-gpu", "--autoplay-policy=no-user-gesture-required", "--no-sandbox", url],
            stdout=log, stderr=log)
    try:
        return got.wait(settings["seconds"] + 45)
    finally:
        browser.terminate()
        try:
            browser.wait(10)
        except subprocess.TimeoutExpired:
            browser.kill()
            browser.wait()
        server.shutdown()
        shutil.rmtree(profile, ignore_errors=True)


def image():
    return docker("build", "-q", "-", input=(HERE / "Dockerfile").read_bytes())


def free_port():
    """One that nobody has at this moment, for TCP and UDP."""
    while True:
        with socket.socket() as tcp, socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
            tcp.bind(("127.0.0.1", 0))
            try:
                udp.bind(tcp.getsockname())
            except OSError:
                continue
            return tcp.getsockname()[1]


def docker(*arguments, **options):
    return subprocess.run(["docker", *arguments], stdout=subprocess.PIPE, check=True, **options).stdout.decode().strip()


def gstreamer(settings, folder, ecdsa=True):
    """In a container that shares our network, so that both sides are on the loopback. It gets
    no folder. The results are copied out of it, as its output can get lost on the way."""
    container = docker("create", "--memory", "1g", "--cpus", "2", "--cap-drop", "ALL",
                       "--security-opt", "no-new-privileges", "--network", f"container:{socket.gethostname()}",
                       image(), "nice", "-n", "19", "python3", "-c", (HERE / "gstreamer.py").read_text(),
                       json.dumps({**settings, "folder": "/results", "ecdsa": ecdsa}))
    try:
        docker("start", container)
        code = docker("wait", container, timeout=settings["seconds"] + 90)
        with open(folder / "gstreamer.log", "w") as log:
            subprocess.run(["docker", "logs", container], stdout=log, stderr=log, check=True)
        if code == "0":
            docker("cp", f"{container}:/results/.", str(folder))
        return code == "0"
    finally:
        docker("rm", "--force", container)


def gstreamer_rsa(settings, folder):
    """As it comes. It cannot connect: the DTLS library of the engine has no RSA."""
    return gstreamer(settings, folder, ecdsa=False)


def mediamtx(program, folder, seconds, archive):
    """MediaMTX listens to the engine and sends what it hears back to it, so the engine gets its
    own sound. Both run in one container that has no network but its loopback."""
    token = secrets.token_urlsafe(24)
    (folder / "mediamtx.yml").write_text(json.dumps({
        "logLevel": "debug", "rtsp": False, "rtmp": False, "hls": False, "srt": False, "moq": False, "webrtc": False,
        "paths": {"loop": {
            "source": "whep://127.0.0.1:50001/whep", "whepBearerToken": token,
            "forward": [{"dest": "whip://127.0.0.1:40000/whip", "whipBearerToken": token}]}}}))
    with tarfile.open(archive) as tar:
        tar.extract("mediamtx", folder, filter="data")
    shutil.copy(program, folder / "engine")
    script = (f"mkdir /results; WEBRTC_LAB_FOLDER=/results WEBRTC_LAB_SECONDS={seconds} WEBRTC_LAB_LISTEN=127.0.0.1 "
              f"WEBRTC_LAB_WHIP=40000 WEBRTC_LAB_WHEP=50001 WEBRTC_LAB_TOKEN={token} "
              "/engine --ignored --exact serves_the_lab & while [ ! -e /results/ready ]; do sleep 0.1; done; "
              "/mediamtx /mediamtx.yml > /results/mediamtx.log 2>&1 & wait %1")
    container = docker("create", "--memory", "1g", "--cpus", "2", "--cap-drop", "ALL", "--network", "none",
                       "--security-opt", "no-new-privileges", image(), "nice", "-n", "19", "bash", "-c", script)
    try:
        for name in ("engine", "mediamtx", "mediamtx.yml"):
            docker("cp", str(folder / name), f"{container}:/{name}")
        docker("start", container)
        code = docker("wait", container, timeout=seconds + 60)
        docker("cp", f"{container}:/results/.", str(folder))
        return int(code)
    finally:
        docker("rm", "--force", container)
        for name in ("engine", "mediamtx"):
            (folder / name).unlink(missing_ok=True)


PEERS = {"chromium": chromium, "chromium-loss": chromium_loss, "gstreamer": gstreamer, "gstreamer-rsa": gstreamer_rsa}


def result(peer, done, code, folder, sent=(660, 1500)):
    engine_report = json.loads((folder / "engine.json").read_text())
    reads = engine_report.pop("reads")
    all_of_it = {"peer": peer, "finished": done, "engine_exit": code, **engine_report,
              "epochs": len({read["epoch"] for read in reads}),
              "lost_frames": sum(read.get("lost", 0) for read in reads),
              "received": channels(folder / "received.f32", sent)}
    if (folder / "listened.f32").exists():
        all_of_it["listened"] = channels(folder / "listened.f32", (440, 1000))
    return all_of_it


def main():
    peer, program, folder = sys.argv[1], sys.argv[2], pathlib.Path(sys.argv[3]).resolve()
    seconds = int(sys.argv[4]) if len(sys.argv) > 4 else 10
    folder.mkdir(parents=True)
    if peer.startswith("gstreamer"):
        # Takes minutes the first time, and the engine would wait for it.
        image()
    if peer == "mediamtx":
        code = mediamtx(program, folder, seconds, os.environ["MEDIAMTX_ARCHIVE"])
        print(json.dumps(result(peer, code == 0, code, folder, (440, 1000)), indent=1))
        return
    whip, whep = free_port(), free_port()
    settings = {"token": secrets.token_urlsafe(24), "seconds": seconds,
                "whip": f"http://127.0.0.1:{whip}/whip", "whep": f"http://127.0.0.1:{whep}/whep"}
    environment = {**os.environ, "WEBRTC_LAB_FOLDER": str(folder), "WEBRTC_LAB_SECONDS": str(seconds + 60),
                   "WEBRTC_LAB_LISTEN": "127.0.0.1", "WEBRTC_LAB_WHIP": str(whip),
                   "WEBRTC_LAB_WHEP": str(whep), "WEBRTC_LAB_TOKEN": settings["token"]}
    with open(folder / "engine.log", "w") as log:
        engine = subprocess.Popen(["nice", "-n", "19", program, "--ignored", "--nocapture", "--exact", "serves_the_lab"],
                                  env=environment, stdout=log, stderr=log)
    try:
        while not (folder / "ready").exists():
            if engine.poll() is not None:
                raise SystemExit(f"The engine did not start: see {folder / 'engine.log'}")
            time.sleep(0.05)
        done = PEERS[peer](settings, folder)
    finally:
        (folder / "stop").touch()
        try:
            engine.wait(30)
        except subprocess.TimeoutExpired:
            engine.kill()
            engine.wait()
    print(json.dumps(result(peer, done, engine.returncode, folder), indent=1))


if __name__ == "__main__":
    main()
