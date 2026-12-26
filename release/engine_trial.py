# SPDX-License-Identifier: Apache-2.0
"""Play a sound with a packed engine, as an ordinary user, on a clean Debian 12.

Debian's own ffmpeg decodes. There is no sound card, and with network control aplay may write to no
file. So there are two runs:

A. Network control off, the real aplay. ALSA records what a card with one fixed format would get.
B. Network control on, a stand-in for aplay that can record within the limits.

Each first with a fresh player, whose volume nobody has set: it must say 50 and sound an eighth as
loud. Then with another one that is set to 100, which leaves every sample as it is in the file.

The real aplay with its limits is not tried here. Without a card, ALSA has only its null sink, which
opens /dev/null for writing alone. The limits refuse that, and a real card does not need it.
Nor is it shown that a real card works, or that the sound comes at the right time.
"""

import array
import http.client
import importlib.util
import json
import math
import os
from pathlib import Path
import platform
import random
import re
import shutil
import signal
import ssl
import struct
import subprocess
import sys
import tempfile
import time

if __name__ == "__main__":  # Started with -I -S. Only `release` comes from the repository, by its exact file.
    _spec = importlib.util.spec_from_file_location("release", Path(__file__).resolve().with_name("__init__.py"),
                                                   submodule_search_locations=[str(Path(__file__).resolve().parent)])
    sys.modules["release"] = importlib.util.module_from_spec(_spec)
    _spec.loader.exec_module(sys.modules["release"])

from release.engine_archive import network_control

LIMIT = 30
RATE = 48000
SECONDS = 6
PORT = 18443
CARD = "plughw:CARD=Trial"
RECORD = """pcm.!plughw {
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
# Each must turn A and B red: what the player tells aplay, and what aplay is told instead.
FAULTS = {"rate": ("48000", "44100"), "channel count": ("2", "1"), "byte order": ("S16_LE", "S16_BE")}
OTHER_SOUND = "other sound than in the file"
OTHER_FORMAT = "the output was told another format"
TOLD = f"-q -t raw -f S16_LE -r {RATE} -c 2 --buffer-time=200000 --period-time=50000 -D {CARD}"
# The stand-in of the engine's tests, and the numbers of the kernel's calls that it needs.
STAND_IN = Path(__file__).resolve().parents[1] / "engine/tests/local_player.rs"
CALLS = {"x86_64": {"PREAD": 17, "READ": 0, "MMAP": 9, "PPOLL": 271},
         "aarch64": {"PREAD": 67, "READ": 63, "MMAP": 222, "PPOLL": 73}}
FRESH, FRESH_LEVEL = 50, .5 ** 3
HEARD = 1 << 28  # bytes; the file has holes, so it takes no such space


RUNS = {"A": "A passed: network control off, the real aplay",
        "B": "B passed: network control on, a stand-in for aplay with the real limits (the real aplay is not tried)"}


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


def quieter(sound, level):
    """What the output must get at this level, rounded to 16 bits as the engine does it."""
    return array.array("h", (int(math.copysign(math.floor(abs(value) * level + .5), value))
                             for value in array.array("h", sound))).tobytes()


def filters(process):
    """How many system-call filters it has."""
    lines = (process / "status").read_text().splitlines()
    return int(next(line for line in lines if line.startswith("Seccomp_filters:")).split()[1])


def running(program):
    """The number of filters of each process that runs this program."""
    found = []
    for process in Path("/proc").iterdir():
        try:
            if process.name.isdigit() and os.readlink(process / "exe") == program:
                found.append(filters(process))
        except OSError:
            pass  # It has just ended, or is not ours.
    return found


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


def stand_in(root, fault):
    """Within the limits, it can only change files that exist, by mapping them."""
    text = re.search(r'^const CONFINED_APLAY: &str = r#"(.*?)"#;$', STAND_IN.read_text(), re.M | re.S)[1]
    first, before = "#!/usr/bin/perl\n", "my $total = "
    require(text.startswith(first) and text.count(before) == 1, "the stand-in for aplay has changed")
    for name, value in {**CALLS[platform.machine()], "HEARD": HEARD}.items():  # PREAD first, as it holds READ
        text = text.replace(name, str(value))
    change = "@ARGV = map { $_ eq '%s' ? '%s' : $_ } @ARGV;\n" % fault if fault else ""
    text = text.replace(before, f"$put->(4, 1) if \"@ARGV\" eq '{TOLD}';\n{before}").replace(first, first + change)
    for name, size in (("heard", HEARD), ("notes", 4096)):
        with (root / name).open("xb") as file:
            file.truncate(size)
    path = root / "aplay"
    path.write_text(text)
    path.chmod(0o755)
    return path


def of_stand_in(root):
    size, starts, sockets, limited, told = struct.unpack("<5Q", (root / "notes").read_bytes()[:40])
    require((starts, sockets, limited) == (1, 0, 1), "the stand-in did not run once and with limits")
    require(told == 1, OTHER_FORMAT)
    with (root / "heard").open("rb") as file:
        return file.read(size)


def trial(engine, root, runtime, run, fault=None, fresh=False):
    network = run == "B"
    library, recorded, state = root / "library", root / "recorded", root / "state"
    library.mkdir()
    state.mkdir(mode=0o700)
    (root / ".asoundrc").write_text(RECORD % recorded)
    sound = make_track(library / "noise.flac")
    aplay = "/usr/bin/aplay"
    if network:
        aplay = stand_in(root, fault)
    elif fault:
        aplay = wrong_aplay(root / "aplay", *fault)
    environment = {"HOME": str(root), "XDG_RUNTIME_DIR": str(runtime), "PATH": "/usr/bin:/bin"}
    options = ["--state", str(state), "--lan-address", f"127.0.0.1:{PORT}"] if network else []
    server = subprocess.Popen([engine, "player", "serve", "--library", library, "--device", CARD,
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
            def control():
                return status().get("lan", {"state": "missing in the status"})

            wait("network control", lambda: control()["state"] != "starting")
            require(control()["state"] == "running", f"network control: {control()}")
            # Nobody is paired, and the certificate is the player's own, so only the refusal is of interest.
            context = ssl._create_unverified_context()
            connection = http.client.HTTPSConnection("127.0.0.1", PORT, timeout=LIMIT, context=context)
            connection.request("GET", "/v1/capabilities")
            require(connection.getresponse().status == 401, "an unpaired device was not refused")
        else:
            require("lan" not in status(), "network control is on")
        listed = ask("list")
        require((listed.returncode, listed.stdout) == (0, "noise.flac\n"), "the library is not listed")
        require(status().get("volume") == FRESH, f"a fresh player does not start at volume {FRESH}")
        if not fresh:
            require(ask("volume", "100").returncode == 0, "the volume was refused")
        require(ask("play", "noise.flac").returncode == 0, "the track was refused")
        # Docker itself sets one for every process here. The player adds one only with --state. The
        # stand-in shows that the limits refuse it a socket, not that they refuse everything they should.
        # What the filters forbid is tested in engine/tests/confined_helper.rs, which bin/check runs,
        # and confined-ffmpeg.yml on both processors.
        names = ["/usr/bin/ffmpeg", *([] if network else ["/usr/bin/aplay"])]
        added = {name: wait(name, lambda: running(name))[0] - filters(Path("/proc/self")) for name in names}
        require(set(added.values()) == {1 if network else 0}, f"system-call filters added: {added}")
        wait("the end of the track", lambda: status()["state"] != "playing")
        end = status()
        require(end["state"] == "stopped" and end["error"] is None, f"the track failed: {end}")
        server.send_signal(signal.SIGTERM)
        require(server.wait(LIMIT) == 0, "the player did not stop cleanly")
    finally:
        server.kill()
        server.wait()
    heard = of_stand_in(root) if network else recorded.read_bytes()
    sound = quieter(sound, FRESH_LEVEL) if fresh else sound
    start = heard.find(sound[:4096])
    require(start >= 0 and start % 4 == 0 and heard[start:start + len(sound)] == sound, OTHER_SOUND)
    require(not any(heard[:start]) and not any(heard[start + len(sound):]), "more sound than in the file")
    before, after = start / 4 / RATE, (len(heard) - start - len(sound)) / 4 / RATE
    volume = f"a fresh player at volume {FRESH}" if fresh else "volume 100"
    print(f"{RUNS[run]}, {volume}: {len(sound) // 4} frames exact, silence {before:.3f} s before and {after:.3f} s after", flush=True)


def check_folder(folder):
    """The unpacked release, as its user finds it."""
    promised, found = json.loads((folder / "release.json").read_text())["network_control"], network_control(folder / "cassist-engine")
    require(promised is found, f"release.json says {promised} about network control, and the engine {found}")
    print(f"release.json and the engine agree: network control {found}", flush=True)

    def check(where):
        return subprocess.run(["./install", "check"], cwd=where, capture_output=True, text=True, timeout=2 * LIMIT)

    done = check(folder)
    require(done.returncode == 0, f"./install check: exit {done.returncode}: {done.stderr.strip()}")
    print(f"./install check: {done.stdout.strip()}", flush=True)
    with tempfile.TemporaryDirectory() as scratch:
        damaged = Path(shutil.copytree(folder, Path(scratch, "damaged")))
        with (damaged / "cassist-engine").open("r+b") as file:
            file.seek(-1, os.SEEK_END)
            last = file.read(1)[0]
            file.seek(-1, os.SEEK_END)
            file.write(bytes([last ^ 1]))
        done = check(damaged)
        require(done.returncode == 2 and "cassist-engine in this folder is missing, or is not the one" in done.stderr,
                f"./install check did not notice a damaged engine: exit {done.returncode}")
    print("./install check noticed a damaged engine", flush=True)


def main():
    require(os.getuid() != 0, "run as an ordinary user")
    require('VERSION_ID="12"' in Path("/etc/os-release").read_text(), "Debian 12 is needed")
    engine = os.path.realpath(sys.argv[1])

    check_folder(Path(engine).parent)

    def play(run, fault=None, fresh=False):
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryDirectory(dir="/dev/shm") as runtime:
            try:
                trial(engine, Path(root), runtime, run, fault, fresh)
            finally:
                (Path(root) / "state").chmod(0o700)  # The player closes it.

    for run in RUNS:
        play(run, fresh=True)
        play(run)
    for run, noticed in (("A", OTHER_SOUND), ("B", OTHER_FORMAT)):
        for name, fault in FAULTS.items():
            try:
                play(run, fault)
            except Refused as reason:
                require(str(reason) == noticed, f"{run}, wrong {name}, but refused for another reason: {reason}")
                print(f"{run} noticed a wrong {name}", flush=True)
            else:
                raise Refused(f"{run} did not notice a wrong {name}")


if __name__ == "__main__":
    try:
        main()
    except Refused as error:
        sys.exit(f"Packed player refused: {error}")
