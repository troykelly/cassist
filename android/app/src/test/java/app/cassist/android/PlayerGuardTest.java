package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Player.Kind;
import org.junit.Test;

/** The cases of custom_components/cassist/tests/test_guard.py, without automations. */
public final class PlayerGuardTest {
    private static final long SECOND = 1_000_000_000L;
    private long now = 1000 * SECOND;
    private PlayerGuard guard = new PlayerGuard(() -> now, false);

    private void block() {
        guard.unknown();
        guard.snapshot(guard.epoch());
    }

    private void allowed(boolean stop, boolean others) {
        for (Kind kind : Kind.values()) assertEquals(kind == Kind.STOP ? stop : others, guard.allows(kind));
    }

    @Test public void everythingIsAllowedWithoutABlock() { allowed(true, true); }

    @Test public void beforeTheSnapshotOnlyStopIsAllowed() {
        guard.unknown();
        assertTrue(guard.needsSnapshot());
        allowed(true, false);
    }

    @Test public void afterTheSnapshotEverythingIsAllowed() {
        block();
        assertFalse(guard.needsSnapshot());
        assertTrue(guard.blocked() && guard.unconfirmed());
        allowed(true, true);
    }

    @Test public void endsAfterSixtyQuietSeconds() {
        block();
        assertEquals(Long.valueOf(1060 * SECOND), guard.due());
        now = 1060 * SECOND - 1;
        guard.tick();
        assertTrue(guard.blocked());
        now++;
        guard.tick();
        assertFalse(guard.blocked() || guard.unconfirmed());
        assertNull(guard.due());
    }

    @Test public void neverEndsWithoutASnapshot() {
        guard.unknown();
        now += 100_000 * SECOND;
        guard.tick();
        assertTrue(guard.blocked());
    }

    @Test public void aSentCommandStartsTheMinuteAgain() {
        block();
        now = 1050 * SECOND;
        guard.sent();
        now = 1100 * SECOND;
        guard.tick();
        assertTrue(guard.blocked());
        now = 1110 * SECOND;
        guard.tick();
        assertFalse(guard.blocked());
    }

    @Test public void aLostWatchNeedsANewSnapshotAndANewMinute() {
        block();
        guard.lost();
        now = 1200 * SECOND;
        guard.tick();
        assertTrue(guard.needsSnapshot());
        allowed(true, false);
        guard.snapshot(guard.epoch());
        assertEquals(Long.valueOf(1260 * SECOND), guard.due());
    }

    @Test public void anAcceptedCommandEndsIt() {
        block();
        guard.accepted(guard.sent());
        assertFalse(guard.blocked());
    }

    @Test public void aStopAcceptedBeforeTheSnapshotEndsItWithTheSnapshot() {
        guard.unknown();
        guard.accepted(guard.sent());
        assertTrue(guard.blocked());
        guard.snapshot(guard.epoch());
        assertFalse(guard.blocked());
    }

    @Test public void aCommandSentBeforeTheUnknownOneProvesNothing() {
        int earlier = guard.sent();
        block();
        guard.accepted(earlier);
        assertTrue(guard.blocked());
    }

    @Test public void anotherUnknownStartsANewBlock() {
        guard.unknown();
        int epoch = guard.sent();
        guard.accepted(epoch);
        guard.unknown();
        guard.snapshot(epoch); // requested before the second unknown
        assertTrue(guard.needsSnapshot());
        guard.snapshot(guard.epoch());
        assertTrue("the old acceptance is gone too", guard.blocked());
    }

    @Test public void theMinuteOfTheOldBlockDoesNotEndTheNewOne() {
        block();
        guard.unknown();
        assertNull(guard.due());
        now += 61 * SECOND;
        guard.tick();
        assertTrue(guard.needsSnapshot());
    }

    @Test public void aBlockFromTheStartIsNoUnconfirmedAction() {
        guard = new PlayerGuard(() -> now, true);
        allowed(true, false);
        assertFalse("no action of ours", guard.unconfirmed());
        guard.snapshot(guard.epoch());
        now += 60 * SECOND;
        guard.tick();
        assertFalse(guard.blocked());
    }
}
