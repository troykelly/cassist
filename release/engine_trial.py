# SPDX-License-Identifier: Apache-2.0
"""Play a sound with a packed engine, as an ordinary user, on a clean Debian 12.

Debian's own ffmpeg decodes, and Debian's own aplay takes the sound. There is no sound card:
ALSA records what a card with one fixed format would get. This shows neither that a real card works
nor that the sound comes at the right time.
"""

import array
import http.client
import json
import os
from pathlib import Path
import random
import signal
import ssl
import subprocess
import sys
import tempfile
import time

LIMIT = 30
RATE = 48000
SECONDS = 6
PORT = 18443
ALSA = """pcm.!plughw {
  @args [ CARD ]
  @args.CARD { type string }
  type plug
  slave {
    pcm { type file slave.pcm { type null } file "%s" format raw }
    format S16_LE
    rate 48000
    channels 2
  }
}
"""
# Each must turn the trial red: what the player tells aplay, and what aplay is told instead.
FAULTS = {"rate": ("48000", "44100"), "channels": ("2", "1"), "byte order": ("S16_LE", "S16_BE")}
OTHER_SOUND = "other sound than in the file"


class Refused(Exception):
    pass


def require(ok, reason):
    if not ok:
        raise Refused(reason)


def make_track(path):
    """Noise that is the same each time, as FLAC, so that every sample can be compared."""
    noise = random.Random(1)
    sound = array.array("h", (noise.randrange(-20000, 20001) for _ in range(2 * RATE * SECONDS))).tobytes()
    subprocess.run(["/usr/bin/ffmpeg", "-nostdin", "-loglevel", "error", "-f", "s16le", "-ar", str(RATE), "-ac", "2",
                    "-i", "pipe:0", str(path)], input=sound, check=True, timeout=LIMIT)
    return sound


def filters(process):
    """How many system-call filters it has."""
    lines = (process / "status").read_text().splitlines()
    return int(next(line for line in lines if line.startswith("Seccomp_filters:")).split()[1])


def decoder():
    """The running ffmpeg's number of filters, as a list, which is empty if it does not run."""
    for process in Path("/proc").iterdir():
        try:
            if process.name.isdigit() and os.readlink(process / "exe") == "/usr/bin/ffmpeg":
                return [filters(process)]
        except OSError:
            pass  # It has just ended, or is not ours.
    return []


def wrong_aplay(path, told, instead):
    path.write_text(f"""#!/usr/bin/python3 -I
import os, sys
arguments = [{instead!r} if argument == {told!r} else argument for argument in sys.argv[1:]]
if arguments == sys.argv[1:]:
    sys.exit(1)
os.execv("/usr/bin/aplay", ["aplay", *arguments])
""")
    path.chmod(0o755)
    return path


def trial(engine, root, runtime, network, fault=None):
    library, recorded, state = root / "library", root / "recorded", root / "state"
    library.mkdir()
    state.mkdir(mode=0o700)
    (root / ".asoundrc").write_text(ALSA % recorded)
    sound = make_track(library / "noise.flac")
    aplay = wrong_aplay(root / "aplay", *fault) if fault else "/usr/bin/aplay"
    environment = {"HOME": str(root), "XDG_RUNTIME_DIR": str(runtime), "PATH": "/usr/bin:/bin"}
    options = ["--state", str(state), "--lan-address", f"127.0.0.1:{PORT}"] if network else []
    server = subprocess.Popen([engine, "player", "serve", "--library", library, "--device", "plughw:CARD=Trial",
                               "--ffmpeg", "/usr/bin/ffmpeg", "--aplay", aplay, *options], env=environment)

    def ask(*command):
        return subprocess.run([engine, "player", *command], env=environment, capture_output=True, text=True,
                              timeout=LIMIT)

    def wait(what, ready):
        end = time.monotonic() + LIMIT
        while not (result := ready()):
            require(server.poll() is None, f"the player ended while waiting for {what}")
            require(time.monotonic() < end, f"timed out: {what}: {ask('status').stdout.strip()}")
            time.sleep(0.01)
        return result

    def status():
        answer = ask("status")
        return json.loads(answer.stdout) if answer.returncode == 0 else {}

    try:
        wait("the player", status)
        if network:
            wait("network control", lambda: status()["lan"]["state"] != "starting")
            require(status()["lan"]["state"] == "running", f"network control: {status()['lan']}")
            # Nobody is paired, and the certificate is the player's own, so only the refusal is of interest.
            context = ssl._create_unverified_context()
            connection = http.client.HTTPSConnection("127.0.0.1", PORT, timeout=LIMIT, context=context)
            connection.request("GET", "/v1/capabilities")
            require(connection.getresponse().status == 401, "an unpaired device was not refused")
        else:
            require("lan" not in status(), "network control is on")
        listed = ask("list")
        require((listed.returncode, listed.stdout) == (0, "noise.flac\n"), "the library is not listed")
        require(ask("play", "noise.flac").returncode == 0, "the track was refused")
        # Docker itself sets one for every process here. The player adds one only with --state. What that
        # one forbids is not tried here, but in confined-ffmpeg.yml.
        added = wait("the decoder", decoder)[0] - filters(Path("/proc/self"))
        require(added == (1 if network else 0), f"the player gave the decoder {added} filters")
        wait("the end of the track", lambda: status()["state"] != "playing")
        end = status()
        require(end["state"] == "stopped" and end["error"] is None, f"the track failed: {end}")
        server.send_signal(signal.SIGTERM)
        require(server.wait(LIMIT) == 0, "the player did not stop cleanly")
    finally:
        server.kill()
        server.wait()
    heard = recorded.read_bytes()
    start = heard.find(sound[:4096])
    require(start >= 0 and start % 4 == 0 and heard[start:start + len(sound)] == sound, OTHER_SOUND)
    require(not any(heard[:start]) and not any(heard[start + len(sound):]), "more sound than in the file")
    before, after = start / 4 / RATE, (len(heard) - start - len(sound)) / 4 / RATE
    print(f"Packed player passed: network control {'on' if network else 'off'}, {len(sound) // 4} frames exact, "
          f"silence {before:.3f} s before and {after:.3f} s after, system-call filters added to ffmpeg: {added}", flush=True)


def main():
    require(os.getuid() != 0, "run as an ordinary user")
    require('VERSION_ID="12"' in Path("/etc/os-release").read_text(), "Debian 12 is needed")
    engine = os.path.realpath(sys.argv[1])

    def play(network, fault=None):
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryDirectory(dir="/dev/shm") as runtime:
            trial(engine, Path(root), runtime, network, fault)

    play(False)
    play(True)
    for name, fault in FAULTS.items():
        try:
            play(False, fault)
        except Refused as reason:
            require(str(reason) == OTHER_SOUND, f"wrong {name}, but refused for another reason: {reason}")
            print(f"Wrong {name} noticed", flush=True)
        else:
            raise Refused(f"a wrong {name} was not noticed")


if __name__ == "__main__":
    try:
        main()
    except Refused as error:
        sys.exit(f"Packed player refused: {error}")
