package app.cassist.android;

import java.util.function.LongSupplier;

/**
 * The quiet minute after a command with an unknown outcome.
 *
 * <p>Pure rules with an injected monotonic clock and no timer. See "Unknown outcomes" in
 * api/app-wire/local-player.md. Every call in this app is from a person.
 */
final class PlayerGuard {
    static final long QUIET_NANOS = 60_000_000_000L;

    private final LongSupplier nanos;
    private boolean blocked;
    private boolean unconfirmed;
    // Counts the blocks. A command or watch that began in an earlier one proves nothing about this one.
    private int epoch;
    private boolean fresh;
    private boolean accepted;
    private Long quietFrom;

    PlayerGuard(LongSupplier nanos, boolean blocked) {
        this.nanos = nanos;
        this.blocked = blocked;
    }

    boolean blocked() { return blocked; }

    /** The block comes from an unknown outcome, and not only from a new start. */
    boolean unconfirmed() { return unconfirmed; }

    int epoch() { return epoch; }

    /** A watch registered from now on is needed. */
    boolean needsSnapshot() { return blocked && !fresh; }

    /** When the block ends if nothing else happens, or null. */
    Long due() { return quietFrom == null ? null : quietFrom + QUIET_NANOS; }

    /** Stopping is safe in any state, so it does not wait for the fresh snapshot. */
    boolean allows(Player.Kind kind) { return !needsSnapshot() || kind == Player.Kind.STOP; }

    /** Note a command that is being sent. Pass the result to {@link #accepted}. */
    int sent() {
        if (quietFrom != null) quietFrom = nanos.getAsLong();
        return epoch;
    }

    /** Only a command sent during this block proves the order. */
    void accepted(int sentIn) {
        if (!blocked || sentIn != epoch) return;
        accepted = true;
        endIfProven();
    }

    /** Start a new block, also during an old one. */
    void unknown() {
        blocked = unconfirmed = true;
        epoch++;
        fresh = accepted = false;
        quietFrom = null;
    }

    /** Note the first snapshot of a watch that was requested in this epoch. */
    void snapshot(int requestedIn) {
        if (!blocked || requestedIn != epoch) return;
        fresh = true;
        quietFrom = nanos.getAsLong();
        endIfProven();
    }

    /** The watch ended: its snapshot no longer counts. */
    void lost() {
        fresh = false;
        quietFrom = null;
    }

    /** End the block if the quiet minute is over. */
    void tick() {
        if (quietFrom != null && nanos.getAsLong() - quietFrom >= QUIET_NANOS) end();
    }

    private void endIfProven() {
        if (fresh && accepted) end();
    }

    private void end() {
        blocked = unconfirmed = fresh = accepted = false;
        quietFrom = null;
    }
}
