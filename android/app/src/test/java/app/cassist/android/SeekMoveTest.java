package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import org.junit.Test;

/** Tracks 7 and 8 are made up. A gesture has the time of its first touch as its name. */
public final class SeekMoveTest {
    private final SeekMove move = new SeekMove();

    /** What the bar does with a finger, unless the gesture was cut off. */
    private void press(long gesture, int at, long instance) {
        assertFalse(move.ignores(gesture, instance));
        move.touch(at, instance);
    }

    @Test public void aFingerSendsOneSeekForItsTrack() {
        press(100, 10, 7);
        assertTrue(move.moved(2000, 7));
        assertFalse(move.latest(7));
        assertEquals(2000, move.shown(50));
        assertEquals(Player.Command.seek(2000, 7), move.end());
        assertNull(move.end());
        assertEquals(50, move.shown(50));
    }

    @Test public void aNewTrackUnderTheFingerEndsTheMove() {
        press(100, 10, 7);
        move.moved(2000, 7);
        assertTrue("the bar lets go", move.latest(8));
        assertNull("the bar reports the end", move.end());
        assertEquals("the new track", 50, move.shown(50));
        assertTrue("the finger moves on", move.ignores(100, 8));
        assertFalse(move.latest(8));
        assertTrue("and is lifted", move.ignores(100, 8));
        assertNull(move.end());
        press(200, 20, 8);
        assertEquals(Player.Command.seek(20, 8), move.end());
    }

    /** Even a bar that goes on reporting the old gesture sends nothing. */
    @Test public void aTouchThatDoesNotCountStaysSoToItsEnd() {
        press(100, 10, 0);
        assertFalse(move.moved(2000, 7));
        assertFalse(move.latest(7));
        assertFalse(move.moved(3000, 7));
        assertEquals(50, move.shown(50));
        assertNull(move.end());
    }

    @Test public void aNewTrackForgetsAKeyThatWaits() {
        assertTrue(move.moved(2000, 7));
        assertFalse("no finger", move.latest(8));
        assertNull(move.end());
        assertEquals(50, move.shown(50));
        assertTrue(move.moved(3000, 8));
        assertEquals(Player.Command.seek(3000, 8), move.end());
    }

    @Test public void aBarThatIsDisabledDuringATouchWorksLater() {
        press(100, 10, 7);
        move.moved(2000, 7);
        assertTrue(move.latest(0));
        assertFalse(move.touching());
        assertNull(move.end());
        assertFalse(move.latest(7));
        assertTrue("the same finger is still down", move.ignores(100, 8));
        assertTrue(move.moved(3000, 7)); // a key
        assertEquals(Player.Command.seek(3000, 7), move.end());
        press(200, 20, 7);
        move.moved(4000, 7);
        assertEquals(Player.Command.seek(4000, 7), move.end());
    }

    /** In a page that scrolls, the bar reports a touch late, or only when the finger is lifted. */
    @Test public void aNewTrackBeforeTheBarReportsTheTouch() {
        assertFalse(move.ignores(100, 7));
        assertFalse(move.latest(8));
        assertFalse(move.ignores(100, 8));
        move.touch(500, 8);
        assertFalse(move.moved(600, 8));
        assertNull(move.end());
        press(200, 20, 8);
        assertEquals(Player.Command.seek(20, 8), move.end());
    }

    @Test public void aTouchThatAndroidTakesAwaySendsNothing() {
        press(100, 10, 7);
        move.moved(2000, 7);
        move.drop();
        assertNull(move.end());
        assertEquals(50, move.shown(50));
        press(200, 20, 7);
        assertEquals(Player.Command.seek(20, 7), move.end());
    }
}
