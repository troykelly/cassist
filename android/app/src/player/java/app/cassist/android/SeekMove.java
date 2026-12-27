package app.cassist.android;

/**
 * What the user does with the position bar, without any view. A position belongs to the track that
 * was shown when the move began, and is never sent for another one.
 */
final class SeekMove {
    private boolean touching;
    /** The track that the user moves in, or 0 if this move does not count. */
    private long track;
    private int value;
    private boolean cut;
    /** The track at the first touch. The bar itself reports a touch later, or only at its end. */
    private long pressed;

    /**
     * Each touch event of the bar. True if this touch was cut off: the bar must not see the rest.
     *
     * @param down a finger has just come down, so a new touch begins
     */
    boolean ignores(boolean down, long instance) {
        if (down) {
            pressed = instance;
            cut = false;
        }
        return cut;
    }

    /** A finger takes the thumb. <code>instance</code> is 0 if no seek can be sent now. */
    void touch(int at, long instance) {
        touching = true;
        track = instance == pressed ? instance : 0;
        value = at;
    }

    /** The thumb moved by a finger, a key or TalkBack. False if this does not count. */
    boolean moved(int to, long instance) {
        if (!touching && track == 0) track = instance;
        value = to;
        return track != 0;
    }

    /** Android took the touch away, for example for a gesture of its own. The bar still reports an end. */
    void drop() { track = 0; }

    boolean touching() { return touching; }

    /** The end of a touch, or some time after the last key. Null if there is nothing to send. */
    Player.Command end() {
        long in = track;
        touching = false;
        track = 0;
        return in == 0 ? null : Player.Command.seek(value, in);
    }

    /**
     * Call this for each new state, with 0 if no seek can be sent now. A move in another track ends
     * here. True if a finger still holds the thumb: the bar must let go of it.
     */
    boolean latest(long instance) {
        if (instance != 0 && (track == 0 || track == instance)) return false;
        boolean held = touching;
        if (held) cut = true;
        touching = false;
        track = 0;
        return held;
    }

    /** What the bar shows: the place of the user's thumb, or else the player's position. */
    long shown(long position) { return track == 0 ? position : value; }
}
