package app.cassist.android;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import java.util.Map;
import org.junit.Test;

public final class SteadyTest {
    private final Steady steady = new Steady();

    @Test public void aTouchJustAfterAMoveIsDroppedToItsEnd() {
        steady.places(Map.of("next", 900, "stop", 1100), 0);
        steady.places(Map.of("next", 700, "stop", 900), 10_000);
        assertTrue(steady.drops(true, 10_399));
        assertTrue("also the end of it, much later", steady.drops(false, 12_000));
        assertFalse("not longer, or taps that are meant would be lost", steady.drops(true, 10_400));
        assertFalse(steady.drops(false, 10_401));
    }

    @Test public void aTouchThatBeganBeforeTheMoveGoesOn() {
        assertFalse(steady.drops(true, 5000));
        steady.moved(5001);
        assertFalse(steady.drops(false, 5002));
        assertTrue(steady.drops(true, 5400));
    }

    @Test public void nothingIsDroppedWhileTheButtonsStay() {
        steady.places(Map.of("next", 900), 0);
        steady.places(Map.of("next", 900), 10_000);
        assertFalse(steady.drops(true, 10_001));
    }

    @Test public void aButtonThatComesOrGoesCountsToo() {
        steady.places(Map.of("next", 900), 0);
        steady.places(Map.of("next", 900, "stop", 1100), 10_000);
        assertTrue(steady.drops(true, 10_001));
        steady.places(Map.of("next", 900), 20_000);
        assertTrue(steady.drops(true, 20_001));
    }
}
