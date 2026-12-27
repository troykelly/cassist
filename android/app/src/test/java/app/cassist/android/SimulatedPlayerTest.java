package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Player.Command;
import app.cassist.android.Player.Kind;
import app.cassist.android.Player.State;
import org.junit.Before;
import org.junit.Test;

/** The simulation behind the same rules as a real player. */
public final class SimulatedPlayerTest extends PlayerFixture {
    private final Object window = new Object();
    private Home home;

    @Before public void begin() {
        home = SimulatedPlayer.home(around(), Runnable::run);
        home.show(window, () -> { });
    }

    private Player.Snapshot now() { return home.view().snapshot(); }
    private void playing(String title, int position) {
        assertEquals(State.PLAYING, now().state());
        assertEquals(title, now().track().title());
        assertEquals(position, now().queue().position());
    }

    @Test public void playsAFolderToItsEnd() {
        assertEquals(State.STOPPED, now().state());
        home.go(Home.Page.BROWSE);
        assertEquals(2, home.view().folder().items().size());
        home.openFolder("tide");
        assertEquals("Early tide", home.view().folder().title());
        home.command(Command.play("tide"));
        assertEquals(CommandResult.ACCEPTED, home.answer);
        playing("1 Morning light", 1);
        advance(192_001);
        playing("2 Harbor notes", 2);
        advance(204_001);
        playing("3 Quiet orbit", 3);
        advance(168_001);
        assertEquals(State.STOPPED, now().state());
    }

    @Test public void everyButtonWorks() {
        home.command(Command.play("tide"));
        advance(10_000);
        home.command(Command.of(Kind.PAUSE));
        assertEquals(10_000, now().track().positionMs());
        advance(60_000);
        home.command(Command.of(Kind.RESUME));
        assertEquals(10_000, now().track().positionMs());
        home.command(Command.of(Kind.PREVIOUS));
        playing("1 Morning light", 1);
        home.command(Command.of(Kind.NEXT));
        playing("2 Harbor notes", 2);
        long before = now().track().instance();
        home.command(Command.of(Kind.PREVIOUS));
        playing("1 Morning light", 1);
        home.command(Command.seek(5000, before));
        assertEquals(CommandResult.TRACK_CHANGED, home.answer);
        home.command(Command.seek(5000, now().track().instance()));
        assertEquals(5000, now().track().positionMs());
        home.command(Command.of(Kind.STOP));
        assertNull(now().track());
        home.command(Command.of(Kind.PAUSE));
        assertEquals(CommandResult.NOTHING_PLAYING, home.answer);
    }

    @Test public void aPausedPlayerStaysPausedInTheOtherTrack() {
        home.command(Command.play("tide"));
        home.command(Command.of(Kind.PAUSE));
        for (var kind : new Kind[]{Kind.NEXT, Kind.PREVIOUS}) {
            home.command(Command.of(kind));
            assertEquals(State.PAUSED, now().state());
            advance(5000);
            assertEquals(0, now().track().positionMs());
        }
        assertEquals("1 Morning light", now().track().title());
    }

    @Test public void previousBeginsALateTrackAgain() {
        home.command(Command.play("tide"));
        home.command(Command.of(Kind.NEXT));
        advance(3001);
        home.command(Command.of(Kind.PREVIOUS));
        playing("2 Harbor notes", 2);
        home.command(Command.of(Kind.PREVIOUS));
        playing("1 Morning light", 1);
    }

    @Test public void aSingleFileHasNoQueue() {
        home.command(Command.play("t2"));
        assertEquals("2 Harbor notes", now().track().title());
        assertNull(now().queue());
        advance(204_001);
        assertEquals(State.STOPPED, now().state());
    }

    @Test public void nothingRunsWhileNobodyLooks() {
        home.command(Command.play("tide"));
        home.hide(window, false);
        assertTrue(timers.isEmpty());
        advance(200_000);
        home.show(window, () -> { });
        playing("2 Harbor notes", 2);
        assertEquals("it went on meanwhile", 8000, now().track().positionMs());
    }

    @Test public void twoSimulationsShareNothing() {
        home.command(Command.play("night"));
        var other = SimulatedPlayer.home(around(), Runnable::run);
        other.show(window, () -> { });
        assertEquals(State.STOPPED, other.view().snapshot().state());
        assertFalse(new java.io.File("simulated").exists());
    }
}
