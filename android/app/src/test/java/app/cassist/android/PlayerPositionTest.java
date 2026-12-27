package app.cassist.android;

import static org.junit.Assert.assertEquals;

import app.cassist.android.Player.State;
import org.junit.Test;

public final class PlayerPositionTest {
    private static final long SECOND = 1_000_000_000L;

    private static Player.Snapshot at(State state, Long duration, long received) {
        return new Player.Snapshot(state, true, new Player.Track(1, "Synthetic", 10_000, 500, duration),
                null, null, state == State.FAILED ? "internal" : null, received);
    }

    @Test public void movesOnlyWhilePlaying() {
        assertEquals(10_500, PlayerPosition.estimate(at(State.PLAYING, null, 0), 0));
        assertEquals(13_500, PlayerPosition.estimate(at(State.PLAYING, null, 0), 3 * SECOND));
        for (State state : new State[]{State.PAUSED, State.STOPPED, State.FAILED})
            assertEquals(10_000, PlayerPosition.estimate(at(state, null, 0), 3 * SECOND));
    }

    @Test public void staysWithinAKnownDuration() {
        assertEquals(12_000, PlayerPosition.estimate(at(State.PLAYING, 12_000L, 0), 60 * SECOND));
        assertEquals(9_000, PlayerPosition.estimate(at(State.PAUSED, 9_000L, 0), 0));
    }

    @Test public void theClockMayWrapAndNeverGoesBack() {
        assertEquals(12_500, PlayerPosition.estimate(at(State.PLAYING, null, Long.MAX_VALUE), Long.MAX_VALUE + 2 * SECOND));
        assertEquals(10_500, PlayerPosition.estimate(at(State.PLAYING, null, 5 * SECOND), SECOND));
    }

    @Test public void isZeroWithoutATrack() {
        assertEquals(0, PlayerPosition.estimate(
                new Player.Snapshot(State.STOPPED, true, null, null, null, null, 0), SECOND));
    }
}
