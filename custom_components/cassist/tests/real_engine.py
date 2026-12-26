"""The real player behind the interface that the end-to-end tests use.

``CASSIST_SYNTHETIC_PLAYER`` names a built ``cassist-engine``. It runs as
``player serve`` on loopback with a synthetic library. The decoder and the sound
output are the stand-ins of engine/tests/local_player.rs, so nothing is heard.

The real player tells nobody what it received. So ``commands``, ``pairings`` and
``upgrades`` count what this side began to send, through wrappers that change
nothing. What the player itself knows comes from its owner's commands.
"""

import array
import asyncio
import base64
import itertools
import json
import os
import platform
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
from contextlib import suppress
from pathlib import Path
from unittest.mock import patch

from custom_components.cassist import _player_link, client

VARIABLE = "CASSIST_SYNTHETIC_PLAYER"
KEEP = "CASSIST_KEEP_SOUND"  # a folder; it gets the synthetic sound of a failed test
LIMIT = 20
TITLE = "02 Synthetic tone"
ALBUM = "01 Synthetic album"
_BROKEN = "not a track"
_LONG = "288000000"  # 100 minutes, which the stand-in plays in ten
_STAND_INS = Path(__file__).resolve().parents[3] / "engine/tests/local_player.rs"
# Whatever happens to the test, the kernel then ends the player as well.
_LAUNCH = """
import ctypes, os, signal, sys
if ctypes.CDLL(None).prctl(1, int(signal.SIGKILL), 0, 0, 0) != 0 or os.getppid() != int(sys.argv[1]):
    sys.exit(1)
os.execv(sys.argv[2], sys.argv[2:])
"""


def _stand_in(*names):
    text = _STAND_INS.read_text(encoding="utf-8")
    return "".join(
        re.search(rf'^const {name}: &str = r#"(.*?)"#;$', text, re.MULTILINE | re.DOTALL)[1] for name in names)


def _decoder():
    """The one that works with the limits of network control; it also fails on our broken file."""
    text, reads = _stand_in("CONFINED_FFMPEG"), "my $end = <$track> =~ s/^fLaC //r;\n"
    if text.count(reads) != 1:
        raise ValueError("engine/tests/local_player.rs: the stand-in for ffmpeg reads its file in another way")
    return text.replace(reads, f'{reads}exit 1 if $end eq "{_BROKEN}";\n')


# Numbers of the kernel's calls, which Perl cannot look up: x86-64 and ARM64.
_CALLS = {
    "x86_64": {"PREAD": 17, "READ": 0, "MMAP": 9, "PPOLL": 271},
    "aarch64": {"PREAD": 67, "READ": 63, "MMAP": 222, "PPOLL": 73},
}
_HEARD = 1 << 28  # bytes of sound; the file has holes, so it takes no such space


def _output():
    """The one that works with the limits of network control."""
    text = _stand_in("CONFINED_APLAY").replace("HEARD", str(_HEARD))
    for name, number in _CALLS[platform.machine()].items():  # PREAD first, as it holds READ
        text = text.replace(name, str(number))
    return text


class RealEngine:
    def __init__(self):
        self.program = str(Path(os.environ[VARIABLE]).resolve(strict=True))
        # The stand-ins end themselves under a parent of any other name, and
        # then every attempt to play fails.
        if Path(self.program).name != "cassist-engine":
            raise ValueError(f"{VARIABLE} must name a file called cassist-engine")
        self.commands, self.codes, self._tokens = [], [], set()
        self.pairings = self.upgrades = 0
        self.pin = None
        self._server = None
        self._writers = []

    async def __aenter__(self):
        # Short, because the path of the player's socket has a limit.
        self.root = Path(tempfile.mkdtemp(prefix="cassist-p-"))
        try:
            for name in ("run", "state"):
                (self.root / name).mkdir(mode=0o700)
            self.decoder = self._program("ffmpeg", _decoder())
            self._program("aplay", _output())
            for name, size in (("heard", _HEARD), ("notes", 4096)):
                with (self.root / name).open("xb") as file:
                    file.truncate(size)
            album = self.root / "library" / ALBUM
            album.mkdir(parents=True)
            self._fill(album)
            with socket.create_server(("127.0.0.1", 0)) as probe:
                self.address = f"127.0.0.1:{probe.getsockname()[1]}"
            self.origin = f"https://{self.address}"
            self._patches = self._watch_our_side()
            await self.start()
        except BaseException:
            with suppress(AssertionError, TimeoutError):  # the first error is the one to show
                await self._end()
            raise
        return self

    def _program(self, name, text):
        path = self.root / name
        path.write_text(text, encoding="utf-8")
        path.chmod(0o700)
        return path

    def _fill(self, album):
        (album / "1 broken.flac").write_text(_BROKEN, encoding="utf-8")
        for name in ("2 first", "3 second"):
            (album / f"{name}.flac").write_text(_LONG, encoding="utf-8")
        (album.parent / f"{TITLE}.flac").write_text(_LONG, encoding="utf-8")

    async def __aexit__(self, *_):
        await self._end()

    async def _end(self):
        for one in getattr(self, "_patches", ()):
            one.stop()
        clean = await self.stop()
        # The decoder cannot write anything down, but it ends with its player.
        stand_ins = self._notes()[8:]
        await self.until(lambda: not any(Path(f"/proc/{pid}").exists() for pid in stand_ins))
        log = "".join(path.read_text(errors="replace") for path in self.root.glob("log.*"))
        for folder in (self.root / "state", self.root / "state/identity", self.root / "state/pairings"):
            if folder.exists():
                folder.chmod(0o700)  # the player shuts them
        shutil.rmtree(self.root)
        for secret in (*self.codes, *self._tokens, TITLE, ALBUM):
            if secret in log:
                raise AssertionError("the player's log holds a code, a token or a name")
        if not clean:
            raise AssertionError("the player did not end cleanly")

    def _notes(self):
        """What the output noted: bytes, starts, sockets, starts with limits; from the ninth on, its processes."""
        notes = self.root / "notes"
        numbers = struct.unpack("<512Q", notes.read_bytes()) if notes.exists() else (0,) * 512
        return numbers[:8 + numbers[1]]

    def _watch_our_side(self):
        """Count connections, commands and tokens; change nothing."""
        connect, receipt, command = client.open_pinned, client._receipt, _player_link.PlayerLink.command

        async def pairing(*arguments):
            self.pairings += 1
            return await connect(*arguments)

        async def upgrade(*arguments):
            self.upgrades += 1
            reader, writer = await connect(*arguments)
            self._writers.append(writer)
            return reader, writer

        def received(*arguments):
            credentials = receipt(*arguments)
            self._tokens.add(credentials._token)
            return credentials

        async def sending(link, one):
            sent = {name: value for name, value in (
                ("kind", one.kind), ("id", one.id), ("positionMs", one.position_ms),
                ("trackInstance", one.track_instance), ("percent", one.percent),
                ("mode", one.mode), ("on", one.on)) if value is not None}
            self.commands.append(sent)
            reply = await command(link, one)
            if reply.outcome == "not_sent":
                self.commands.remove(sent)
            return reply

        patches = [
            patch.object(client, "open_pinned", pairing), patch.object(_player_link, "open_pinned", upgrade),
            patch.object(client, "_receipt", received), patch.object(_player_link.PlayerLink, "command", sending),
        ]
        for one in patches:
            one.start()
        return patches

    # The process

    def _launch(self):
        assert self._server is None
        number = len(list(self.root.glob("log.*")))
        with open(self.root / f"log.{number}", "xb") as log:
            # From this thread: the kernel's promise is bound to it.
            self._server = subprocess.Popen(
                [sys.executable, "-ISB", "-c", _LAUNCH, str(os.getpid()), self.program, "player", "serve",
                 "--library", self.root / "library", "--device", "plughw:stub",
                 "--ffmpeg", self.decoder, "--aplay", self.root / "aplay",
                 "--lan-address", self.address, "--state", self.root / "state"],
                env=self._environment(), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=log,
            )

    async def start(self):
        self._launch()
        await self.until(lambda: self._server.poll() is not None or self._runs())
        assert self._server.poll() is None, "the player ended at its start"

    async def stop(self):
        """Ask it to end; return whether it did so by itself and without an error."""
        server, self._server = self._server, None
        if server is None:
            return True
        server.send_signal(signal.SIGCONT)
        server.send_signal(signal.SIGTERM)
        try:
            return await asyncio.to_thread(server.wait, LIMIT) == 0
        except subprocess.TimeoutExpired:
            server.kill()
            await asyncio.to_thread(server.wait)
            return False

    def freeze(self):
        """It takes nothing in and answers nothing, but its connections stay."""
        self._server.send_signal(signal.SIGSTOP)

    def thaw(self):
        self._server.send_signal(signal.SIGCONT)

    def _environment(self):
        return {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "HOME": str(self.root), "TMPDIR": str(self.root),
                "XDG_RUNTIME_DIR": str(self.root / "run")}

    # What its owner does

    def owner(self, *arguments):
        done = subprocess.run(
            [self.program, "player", *arguments], env=self._environment(), stdin=subprocess.DEVNULL,
            capture_output=True, text=True, timeout=LIMIT, check=False,
        )
        if done.returncode != 0:
            # Without the output, which could hold a code.
            raise AssertionError(f"player {arguments[0]} failed with {done.returncode}")
        return done.stdout

    def status(self):
        return json.loads(self.owner("status"))

    def _runs(self):
        try:
            return self.status()["lan"]["state"] == "running"
        except AssertionError:
            return False  # it does not listen yet

    def code(self):
        lines = self.owner("pair").splitlines()
        assert self.origin in lines, "the player shows another address"
        code = max(lines, key=len)
        envelope = json.loads(base64.urlsafe_b64decode(code + "=" * (-len(code) % 4)))
        self.pin = envelope["spkiSha256"]
        self.codes.append(code)
        return code

    def paired(self):
        """IDs of the pairings that the player lists."""
        return re.findall(r"^(\d+) +(?:control|view only) ", self.owner("paired"), re.MULTILINE)

    def forget_pairings(self):
        for number in self.paired():
            self.owner("unpair", number)
        self._tokens.clear()

    # Like the fake engine

    @property
    def connections(self):
        return sum(not writer.transport.is_closing() for writer in self._writers)

    async def restart(self):
        assert await self.stop(), "the player did not end cleanly"
        await self.start()

    async def drop(self):
        """Cut our end of every connection, as the kernel does for a killed process."""
        for writer in self._writers:
            writer.transport.abort()

    async def settled(self):
        """The real player does not say what was acknowledged; tests wait for what is shown."""

    async def until(self, condition):
        end = time.monotonic() + LIMIT
        while not condition():
            if time.monotonic() > end:
                raise TimeoutError
            await asyncio.sleep(0.02)


class SoundEngine(RealEngine):
    """The same with the real ffmpeg and real files; only the sound card is a stand-in.

    Each track is one steady tone of its own pitch, so what arrives at the card
    tells which track it came from, and for how long.
    """

    FFMPEG = Path("/usr/bin/ffmpeg")
    # Name, pitch in Hz, seconds. The player gives an output that takes everything at
    # once two seconds of sound in one.
    TRACKS = (("1 one.flac", 300, 16), ("2 two.mp3", 500, 12), ("3 three.flac", 700, 6), ("4 four.mp3", 900, 4))
    # The first names all three, the second only an artist, and the others nothing.
    NAMES = (
        (("title", "Synthetic: one / first"), ("artist", "Synthetic artist"), ("album", "Synthetic album")),
        (("artist", "Synthetic second artist"),), (), (),
    )
    _WINDOW = 2400  # frames, 50 ms
    # The highest sample of a piece of these files at full volume, least and most.
    _LEVELS = (2000, 6000)
    # Of the player. One that nobody has set starts at 50. A test that sets it says so here, before
    # it plays: a tone that is too quiet or too loud for the volume is not taken for a tone.
    volume = 50

    def _fill(self, album):
        self.decoder = self.FFMPEG
        for (name, pitch, seconds), names in zip(self.TRACKS, self.NAMES, strict=True):
            # Without ffmpeg this raises, so the test fails and is not skipped.
            subprocess.run(
                [self.FFMPEG, "-nostdin", "-loglevel", "error", "-f", "lavfi",
                 "-i", f"sine=frequency={pitch}:sample_rate=48000:duration={seconds}", "-ac", "2",
                 *(part for key, value in names for part in ("-metadata", f"{key}={value}")),
                 album / name],
                env=self._environment(), check=True, timeout=LIMIT,
            )

    def __init__(self):
        super().__init__()
        self._pieces = []

    def sound(self):
        """What the card got so far, in pieces of 50 ms: a pitch, 0 for silence, None for anything else.

        A piece in which a tone begins, ends or changes is None.
        """
        size = self._WINDOW * 4
        # Counted before it is read: the rest of the file is no sound.
        whole = self._notes()[0] // size
        with (self.root / "heard").open("rb") as file:
            file.seek(len(self._pieces) * size)
            while len(self._pieces) < whole:
                self._pieces.append(self._pitch(file.read(size)))
        return self._pieces.copy()

    def _pitch(self, piece):
        samples = array.array("h", piece)
        if sys.byteorder == "big":
            samples.byteswap()
        left = samples[0::2]
        if left != samples[1::2]:
            raise AssertionError("left and right differ")
        if not any(left):
            return 0
        # The player's slider: half way is an eighth of the level. Quieter than this is the rest of a
        # coder, or music that nobody hears; louder is a volume that nobody has set.
        least, most = (level * (self.volume / 100) ** 3 for level in self._LEVELS)
        if not least < max(map(abs, left)) < most:
            return None
        # A tone must fill the whole piece. To count its waves is not enough: a piece that
        # is partly silent has as many as a full one of a lower tone. So each half wave must
        # have the right length, and the first and the last must reach the ends.
        turns = [at for at, (one, two) in enumerate(itertools.pairwise(left), 1) if (one < 0) != (two < 0)]
        for _, pitch, _ in self.TRACKS:
            half = 24000 / pitch
            if (turns and max(turns[0], len(left) - turns[-1]) <= half * 1.15
                    and all(abs(two - one - half) <= half * 0.15 for one, two in itertools.pairwise(turns))):
                return pitch
        return None

    @staticmethod
    def seconds(pieces, pitch):
        return pieces.count(pitch) / 20

    @classmethod
    def faults(cls, pieces, lengths, silence):
        """What is wrong with all that the card got; nothing if all is well.

        ``lengths`` holds the seconds of each tone, least and most, in the order in
        which they must come; ``silence`` is the most seconds without a tone.
        """
        # A tone that comes back after another one is in the list twice.
        order = [pitch for pitch, _ in itertools.groupby(piece for piece in pieces if piece)]
        found = [] if order == list(lengths) else [f"order {order}"]
        for pitch, (least, most) in lengths.items():
            if not least <= (got := cls.seconds(pieces, pitch)) <= most:
                found.append(f"{got} s of {pitch} Hz, not {least} to {most}")
        if (got := cls.seconds(pieces, 0)) > silence:
            found.append(f"{got} s of silence, at most {silence}")
        if (got := cls.seconds(pieces, None)) >= 1:
            found.append(f"{got} s that are neither a tone nor silence")
        if found:
            # All of it, as runs: without this, nobody can tell later what was wrong.
            found.append("heard " + ", ".join(
                f"{pitch}: {len(list(run)) / 20} s" for pitch, run in itertools.groupby(pieces)))
        return found

    def around(self, pieces, lengths):
        """The pieces around each place where a tone comes that should not, for whoever reads the log.

        Each with its time, what it was taken for, how often the sound crosses zero in it (a full
        piece of 300 Hz has 29 or 30), and which part of it is not silent.
        """
        order, wrong, last = list(lengths), [], None
        for at, pitch in enumerate(pieces):
            if pitch and pitch != last:
                if last is not None and (last not in order or order[order.index(last) + 1:][:1] != [pitch]):
                    wrong.append(at)
                last = pitch
        lines, size = [], self._WINDOW * 4
        with (self.root / "heard").open("rb") as file:
            for at in sorted({near for one in wrong for near in range(one - 4, one + 5) if 0 <= near < len(pieces)}):
                file.seek(at * size)
                samples = array.array("h", file.read(size))
                if sys.byteorder == "big":
                    samples.byteswap()
                left = samples[0::2]
                turns = sum((one < 0) != (two < 0) for one, two in itertools.pairwise(left))
                heard = [place for place, one in enumerate(left) if one]
                part = f"{heard[0] / 48:.1f} to {heard[-1] / 48:.1f} ms" if heard else "silent"
                lines.append(f"{at / 20:.2f} s: {pieces[at]}, {turns} crossings, {part}")
        return "\n".join(lines) or "the order is right"

    def keep(self):
        """After a failure, save the sound itself where the caller of the tests asked for it."""
        if folder := os.environ.get(KEEP):
            path = Path(folder, f"sound-{time.time_ns()}.s16le")
            with (self.root / "heard").open("rb") as file:
                path.write_bytes(file.read(self._notes()[0]))
