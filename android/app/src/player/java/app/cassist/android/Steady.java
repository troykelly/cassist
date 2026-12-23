package app.cassist.android;

import java.util.Map;

/**
 * Drops a touch that begins just after a button came, went or moved. The finger was meant for what
 * stood there before: a second tap on Next must not hit Stop.
 */
final class Steady {
    /** Long enough for a second tap, and short enough that nobody waits for it. */
    static final int MILLIS = 400;

    private Map<?, ?> places = Map.of();
    private boolean moved, dropping;
    private long since;

    /** Call after each layout, with the place of each button that can be seen. Scrolling is no move. */
    void places(Map<?, ?> latest, long now) {
        if (!latest.equals(places)) moved(now);
        places = latest;
    }

    void moved(long now) {
        moved = true;
        since = now;
    }

    /** For each touch event. True if nothing may see it. <code>down</code>: a first finger begins a new touch. */
    boolean drops(boolean down, long now) {
        if (down) dropping = moved && now - since < MILLIS;
        return dropping;
    }
}
