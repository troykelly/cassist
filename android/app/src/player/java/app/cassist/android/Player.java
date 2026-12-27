package app.cassist.android;

import java.util.List;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;

/**
 * Values and calls of the local player, version 1, as in api/app-wire/local-player.md.
 *
 * <p>Titles, identifiers and cursors are private. So no <code>toString</code> shows them.
 */
final class Player {
    private Player() { }

    enum State { STOPPED, PLAYING, PAUSED, FAILED }

    /** <code>durationMs</code> is null if the player does not know it. */
    record Track(long instance, String title, long positionMs, int sampleAgeMs, Long durationMs) {
        @Override public String toString() { return "Track"; }
    }

    record Queue(int position, int length, boolean truncated) { }

    record Skipped(int count, String lastTitle, String lastError) {
        @Override public String toString() { return "Skipped"; }
    }

    /** <code>receivedNanos</code> is the time of the monotonic clock when the message arrived. */
    record Snapshot(State state, boolean controlAllowed, Track track, Queue queue, Skipped skipped,
                    String error, long receivedNanos) {
        @Override public String toString() { return "Snapshot " + state; }
    }

    record Item(String id, boolean folder, String title) {
        @Override public String toString() { return "Item"; }
    }

    /** The title of the library root is null, and so is the cursor of the last page. */
    record Page(String id, String title, List<Item> items, String nextCursor, boolean truncated) {
        Page { items = List.copyOf(items); }
        @Override public String toString() { return "Page"; }
    }

    enum Kind { PLAY, PAUSE, RESUME, NEXT, PREVIOUS, STOP, SEEK }

    record Command(Kind kind, String id, long positionMs, long trackInstance) {
        static Command play(String id) { return new Command(Kind.PLAY, Objects.requireNonNull(id), 0, 0); }
        static Command seek(long positionMs, long trackInstance) { return new Command(Kind.SEEK, null, positionMs, trackInstance); }
        static Command of(Kind kind) {
            if (kind == Kind.PLAY || kind == Kind.SEEK) throw new IllegalArgumentException("Needs a value");
            return new Command(kind, null, 0, 0);
        }
        @Override public String toString() { return "Command " + kind; }
    }

    /** NOT_SENT: not a byte was written. ERROR: the engine says that the player never got it. */
    enum Outcome { ACCEPTED, REJECTED, ERROR, UNKNOWN, NOT_SENT }

    /** <code>code</code> is the reason of REJECTED or the code of ERROR, otherwise null. */
    record Reply(Outcome outcome, String code) { }

    /** Why no connection was made. */
    enum Refusal {
        /** No answer, or 429 or 503. */
        UNAVAILABLE,
        /** 401: the pairing has ended or was removed. */
        UNAUTHORIZED,
        /** Not proven to be the paired player. Nothing was sent to it. */
        NOT_CONFIRMED,
        /** It is the player, but it does not follow this contract. */
        UPDATE_NEEDED
    }

    static final class NotConnected extends Exception {
        private static final long serialVersionUID = 1L;
        final Refusal refusal;
        /** What the engine asked for, or 0. */
        final long retryAfterMs;
        /** The person hears of it, and the app looks on: it may be at another address. */
        final boolean goesOn;
        /** The engine answered and knows this phone, but it has no access for now. Its word for the reason, or null. */
        final String noAccess;
        NotConnected(Refusal refusal, long retryAfterMs) { this(refusal, retryAfterMs, false, null); }
        NotConnected(Refusal refusal, long retryAfterMs, boolean goesOn, String noAccess) {
            super("Not connected: " + refusal);
            this.refusal = refusal;
            this.retryAfterMs = retryAfterMs;
            this.goesOn = goesOn;
            this.noAccess = noAccess;
        }
    }

    /** A watch or browse failed with a base error code, or with "lost". */
    static final class RequestFailed extends Exception {
        private static final long serialVersionUID = 1L;
        final String code;
        /** What the engine asked for, or 0. */
        final long retryAfterMs;
        RequestFailed(String code, long retryAfterMs) {
            super("Request failed: " + code);
            this.code = code;
            this.retryAfterMs = retryAfterMs;
        }
    }

    /** All calls come on the one lane that the opener was given. */
    interface Events {
        /** A later snapshot. The first one is the result of {@link Link#watch}. */
        void snapshot(Snapshot snapshot);
        /** The engine ended the live watch. The connection is still open. */
        void watchEnded(String code);
        /**
         * The connection is gone. Called once, unless close() came first. Open requests end right after it.
         *
         * @param malformed the engine broke the contract, so nothing that it said may be used any more
         */
        void lost(boolean malformed);
    }

    /**
     * One live connection. It never reconnects and never sends a command twice.
     *
     * <p>Call it only on its lane. Its futures complete there too. At most one watch, one browse,
     * one stop and one other command may be open at a time; another one is a mistake of the caller.
     */
    interface Link {
        /** A new one after each start of the engine. */
        String instance();
        /** Closes an old watch and registers a new one. Fails with RequestFailed. */
        CompletableFuture<Snapshot> watch();
        /** Never fails: every outcome is a reply. */
        CompletableFuture<Reply> command(Command command);
        /** One page; without an identifier that of the library root. Fails with RequestFailed. */
        CompletableFuture<Page> browse(String id, String cursor);
        /**
         * For good. Open commands become UNKNOWN. Completes when the engine has ended the connection
         * too, or after 2 seconds: until then it can refuse another one.
         */
        CompletableFuture<Void> close();
    }

    /**
     * @param link fails with NotConnected
     * @param cancel ends the attempt soon, without credentials if they have not left yet. A link can
     *               still come from it, and must then be closed. Only for the lane
     */
    record Opening(CompletableFuture<Link> link, Runnable cancel) { }

    interface Opener {
        /** One attempt. */
        Opening open(Events events);
    }
}
