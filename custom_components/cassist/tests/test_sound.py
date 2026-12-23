"""Does the judgement about real sound in test_real_engine.py notice what is wrong? No player here."""

import unittest

from custom_components.cassist.tests.real_engine import SoundEngine

ONE, TWO, THREE, FOUR = (pitch for _, pitch, _ in SoundEngine.TRACKS)
LENGTHS = {ONE: (7, 16), TWO: (7.7, 8.3), THREE: (5.7, 6.3), FOUR: (3.7, 4.3)}


def sound(*parts):
    """Pairs of a pitch and seconds, as pieces of 50 ms."""
    return [pitch for pitch, seconds in parts for _ in range(round(seconds * 20))]


class SoundTest(unittest.TestCase):
    def faults(self, *parts):
        return SoundEngine.faults(sound(*parts), LENGTHS, silence=7)

    def test_pauses_and_the_ends_of_a_coder_are_fine(self):
        self.assertEqual([], self.faults(
            (0, 0.2), (None, 0.05), (ONE, 4), (0, 1), (ONE, 4), (None, 0.05), (TWO, 2), (0, 1), (TWO, 6),
            (0, 0.7), (THREE, 6), (FOUR, 4)))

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
