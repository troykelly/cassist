"""The quiet minute as pure rules, with a clock that only the test moves."""

import unittest

from custom_components.cassist._guard import Guard

OTHERS = ("play", "pause", "resume", "next", "previous", "seek")


class GuardTest(unittest.TestCase):
    def setUp(self):
        self.now = 1000.0
        self.guard = Guard(lambda: self.now, blocked=False)

    def block(self, *, fresh=True):
        self.guard.unknown()
        if fresh:
            self.guard.snapshot(self.guard.epoch)

    def test_everything_is_allowed_without_a_block(self):
        for kind in ("stop", *OTHERS):
            for person in (True, False):
                self.assertIsNone(self.guard.refusal(kind, person=person))

    def test_before_the_snapshot_only_a_persons_stop_is_allowed(self):
        self.block(fresh=False)
        self.assertTrue(self.guard.needs_snapshot)
        self.assertIsNone(self.guard.refusal("stop", person=True))
        self.assertEqual(self.guard.refusal("stop", person=False), "automation_refused")
        for kind in OTHERS:
            self.assertEqual(self.guard.refusal(kind, person=True), "still_checking")
            self.assertEqual(self.guard.refusal(kind, person=False), "automation_refused")

    def test_after_the_snapshot_a_person_may_do_everything_and_an_automation_nothing(self):
        self.block()
        self.assertFalse(self.guard.needs_snapshot)
        for kind in ("stop", *OTHERS):
            self.assertIsNone(self.guard.refusal(kind, person=True))
            self.assertEqual(self.guard.refusal(kind, person=False), "automation_refused")

    def test_ends_after_sixty_quiet_seconds(self):
        self.block()
        self.assertEqual(self.guard.due, 1060)
        self.now = 1059.9
        self.guard.tick()
        self.assertTrue(self.guard.blocked)
        self.now = 1060
        self.guard.tick()
        self.assertFalse(self.guard.blocked)
        self.assertIsNone(self.guard.due)

    def test_never_ends_without_a_snapshot(self):
        self.block(fresh=False)
        self.now += 100_000
        self.guard.tick()
        self.assertTrue(self.guard.blocked)

    def test_a_sent_command_starts_the_minute_again(self):
        self.block()
        self.now = 1050
        self.guard.sent()
        self.now = 1100
        self.guard.tick()
        self.assertTrue(self.guard.blocked)
        self.now = 1110
        self.guard.tick()
        self.assertFalse(self.guard.blocked)

    def test_a_lost_watch_needs_a_new_snapshot_and_a_new_minute(self):
        self.block()
        self.guard.lost()
        self.now = 1200
        self.guard.tick()
        self.assertTrue(self.guard.needs_snapshot)
        self.assertEqual(self.guard.refusal("pause", person=True), "still_checking")
        self.guard.snapshot(self.guard.epoch)
        self.assertEqual(self.guard.due, 1260)

    def test_an_accepted_command_ends_it(self):
        self.block()
        self.guard.accepted(self.guard.sent())
        self.assertFalse(self.guard.blocked)

    def test_a_stop_accepted_before_the_snapshot_ends_it_with_the_snapshot(self):
        self.block(fresh=False)
        self.guard.accepted(self.guard.sent())
        self.assertTrue(self.guard.blocked)
        self.guard.snapshot(self.guard.epoch)
        self.assertFalse(self.guard.blocked)

    def test_a_command_sent_before_the_unknown_one_proves_nothing(self):
        earlier = self.guard.sent()
        self.block()
        self.guard.accepted(earlier)
        self.assertTrue(self.guard.blocked)

    def test_another_unknown_starts_a_new_block(self):
        self.block(fresh=False)
        epoch = self.guard.sent()
        self.guard.accepted(epoch)
        self.guard.unknown()
        self.guard.snapshot(epoch)  # requested before the second unknown
        self.assertTrue(self.guard.needs_snapshot)
        self.guard.snapshot(self.guard.epoch)
        self.assertTrue(self.guard.blocked)  # the old acceptance is gone too

    def test_the_minute_of_the_old_block_does_not_end_the_new_one(self):
        self.block()
        self.guard.unknown()
        self.assertIsNone(self.guard.due)
        self.now += 61
        self.guard.tick()
        self.assertTrue(self.guard.needs_snapshot)

    def test_starts_blocked_after_an_unsettled_run(self):
        guard = Guard(lambda: self.now, blocked=True)
        self.assertEqual(guard.refusal("pause", person=False), "automation_refused")
        guard.snapshot(guard.epoch)
        self.now += 60
        guard.tick()
        self.assertFalse(guard.blocked)


if __name__ == "__main__":
    unittest.main()
