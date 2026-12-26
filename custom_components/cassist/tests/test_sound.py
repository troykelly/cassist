"""Does the judgement about real sound in test_real_engine.py notice what is wrong? No player here."""

import array
import math
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from custom_components.cassist.tests.real_engine import SoundEngine

ONE, TWO, THREE, FOUR = (pitch for _, pitch, _ in SoundEngine.TRACKS)
LENGTHS = {ONE: (7, 16), TWO: (7.7, 8.3), THREE: (5.7, 6.3), FOUR: (3.7, 4.3)}


WINDOW = SoundEngine._WINDOW


def tone(pitch, frames, start=0, volume=SoundEngine.volume):
    """Samples of one channel, as loud as the test files at this volume; 0 is silence."""
    return [round(2896 * (volume / 100) ** 3 * math.sin(2 * math.pi * pitch * at / 48000)) for at in range(start, start + frames)]


def read(samples):
    """The pieces that the real reading makes of these samples; the card gets both channels."""
    both = array.array("h", [one for one in samples for _ in range(2)])
    if sys.byteorder == "big":
        both.byteswap()
    raw, size = both.tobytes(), WINDOW * 4
    return [SoundEngine._pitch(SoundEngine, raw[at:at + size]) for at in range(0, len(raw) - size + 1, size)]


def sound(*parts):
    """Pairs of a pitch and seconds, as pieces of 50 ms."""
    return [pitch for pitch, seconds in parts for _ in range(round(seconds * 20))]


class PitchTest(unittest.TestCase):
    """Sound begins, pauses and ends anywhere in a piece, not only at its edge."""

    def test_a_full_piece_is_its_tone_wherever_the_wave_begins(self):
        for pitch in LENGTHS:
            for start in range(0, 48000, 161):
                self.assertEqual(read(tone(pitch, WINDOW, start)), [pitch], (pitch, start))
        self.assertEqual(read([0] * WINDOW), [0])

    def test_a_tone_that_does_not_fit_the_volume_is_none(self):
        """The right pitch at the wrong level: too quiet to be heard, or as loud as nobody has set it."""
        for expected in (100, 50, 35):
            with patch.object(SoundEngine, "volume", expected):
                for played in (100, 50, 35, 10):
                    with self.subTest(expected=expected, played=played):
                        self.assertEqual(read(tone(ONE, WINDOW, volume=played)), [ONE if played == expected else None])

    def test_a_piece_that_is_partly_silent_is_never_another_tone(self):
        for pitch in LENGTHS:
            for percent in range(1, 100):
                frames = WINDOW * percent // 100
                quiet, start = [0] * (WINDOW - frames), percent * 13
                part = tone(pitch, frames, start)
                half = len(quiet) // 2
                for name, piece in (("end", part + quiet), ("beginning", quiet + part),
                                    ("middle", quiet[:half] + part + quiet[half:]),
                                    ("both ends", part[:frames // 2] + quiet + part[frames // 2:])):
                    self.assertIn(read(piece)[0], (pitch, None) if percent > 90 else (None,), (pitch, percent, name))

    def test_a_piece_with_two_tones_is_never_a_third_one(self):
        for one in LENGTHS:
            for two in LENGTHS:
                for percent in range(1, 100):
                    frames = WINDOW * percent // 100
                    piece = tone(one, frames, percent * 13) + tone(two, WINDOW - frames, percent * 29)
                    self.assertIn(read(piece)[0], (one, two, None), (one, two, percent))


class SoundTest(unittest.TestCase):
    def faults(self, *parts):
        return SoundEngine.faults(sound(*parts), LENGTHS, silence=7)

    def test_pauses_and_the_ends_of_a_coder_are_fine(self):
        self.assertEqual([], self.faults(
            (0, 0.2), (None, 0.05), (ONE, 4), (0, 1), (ONE, 4), (None, 0.05), (TWO, 2), (0, 1), (TWO, 6),
            (0, 0.7), (THREE, 6), (FOUR, 4)))

    def test_samples_are_judged_the_same_wherever_the_pieces_begin(self):
        def samples(*parts):
            return [one for pitch, seconds in parts for one in tone(pitch, round(seconds * 48000), 1234)]

        lengths = {ONE: (0.8, 1.2), TWO: (1.7, 2.3), THREE: (0.8, 1.2), FOUR: (0.8, 1.2)}
        good = samples((ONE, 0.6), (0, 0.33), (ONE, 0.4), (TWO, 1), (0, 0.33), (TWO, 1), (0, 0.07), (THREE, 1), (FOUR, 1))
        # A tenth of a second always fills one whole piece. Less can be missed.
        back = samples((ONE, 1), (TWO, 1), (ONE, 0.1), (TWO, 1), (THREE, 1), (FOUR, 1))
        for shift in range(0, WINDOW, 480):
            with self.subTest(shift=shift):
                self.assertEqual([], SoundEngine.faults(read([0] * shift + good), lengths, silence=1))
                self.assertIn(f"order {[ONE, TWO, ONE, TWO, THREE, FOUR]}",
                              SoundEngine.faults(read([0] * shift + back), lengths, silence=1))

    def test_a_wrong_order_explains_itself(self):
        engine = object.__new__(SoundEngine)  # without a player
        engine.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        samples = tone(ONE, 4 * WINDOW) + tone(TWO, 4 * WINDOW) + tone(ONE, 2 * WINDOW) + tone(TWO, 5 * WINDOW // 2)
        both = array.array("h", [one for one in samples for _ in range(2)])
        if sys.byteorder == "big":
            both.byteswap()
        (engine.root / "heard").write_bytes(both.tobytes())
        pieces = read(samples)
        self.assertEqual(pieces, [ONE] * 4 + [TWO] * 4 + [ONE] * 2 + [TWO] * 2)
        text = engine.around(pieces, {ONE: (), TWO: ()})
        self.assertIn(f"0.35 s: {TWO}, 49 crossings, 0.0 to 50.0 ms", text)
        self.assertIn(f"0.40 s: {ONE}, 29 crossings", text)
        self.assertNotIn("0.15 s", text)  # the change that is right
        self.assertEqual(engine.around(pieces[:8], {ONE: (), TWO: ()}), "the order is right")

    def test_every_fault_is_noticed(self):
        for name, *parts in (
            ("nothing",),
            ("the first again inside the second", (ONE, 8), (TWO, 4), (ONE, 5), (TWO, 4), (THREE, 6), (FOUR, 4)),
            ("the first again before the last", (ONE, 7), (TWO, 8), (THREE, 6), (ONE, 9), (FOUR, 4)),
            ("43 seconds of a first track of 16", (ONE, 43), (TWO, 8), (THREE, 6), (FOUR, 4)),
            ("the first starts over", (ONE, 8), (0, 1), (ONE, 16), (TWO, 8), (THREE, 6), (FOUR, 4)),
            ("30 seconds of silence", (ONE, 8), (TWO, 8), (0, 30), (THREE, 6), (FOUR, 4)),
            ("the third in two parts around the last", (ONE, 8), (TWO, 8), (THREE, 3), (FOUR, 4), (THREE, 3)),
            ("the second is short", (ONE, 8), (TWO, 7), (THREE, 6), (FOUR, 4)),
            ("the last is missing", (ONE, 8), (TWO, 8), (THREE, 6)),
            ("the order is wrong", (TWO, 8), (ONE, 8), (THREE, 6), (FOUR, 4)),
            ("a second of noise", (ONE, 8), (None, 1), (TWO, 8), (THREE, 6), (FOUR, 4)),
        ):
            with self.subTest(name):
                self.assertNotEqual([], self.faults(*parts))


if __name__ == "__main__":
    unittest.main()
