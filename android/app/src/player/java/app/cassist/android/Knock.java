package app.cassist.android;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Collections;
import java.util.HashSet;
import java.util.Map;
import java.util.Random;
import java.util.Set;
import java.util.concurrent.Executor;
import java.util.concurrent.RejectedExecutionException;
import java.util.function.Consumer;

/**
 * Finds out at which of its addresses a chosen Cassist answers: "An address found before pairing" in api/v1/README.md.
 * It does the TLS handshake and nothing more. That proves that the announced key is there, and not whose Cassist it is.
 * Use it on its lane; the end comes there too.
 */
final class Knock {
    enum Answer {
        PASSED,
        /** The right key at the right address, but the dates of the certificate do not fit. */
        DATES, NONE,
        /** There is no address that this phone may try. */
        NOWHERE
    }

    /** Blocks for at most five seconds, and ends soon once the binding is invalid. */
    interface Handshake { Answer at(LocalOrigin place, String id, DirectLocalSession.Binding way); }

    /** @param place where it answered, or null */
    record Ended(Answer answer, LocalOrigin place) { }

    static final int MOST = 8, AT_ONCE = 4;

    private final Handshake handshake;
    private final Executor workers, lane;
    private final Random random;
    private Consumer<Ended> listener;
    private final ArrayDeque<Map.Entry<LocalOrigin, DirectLocalSession.Binding>> waiting = new ArrayDeque<>();
    private final Set<DirectLocalSession.Binding> open = new HashSet<>();
    private boolean dates;

    /** <code>workers</code> may be asked for {@link #AT_ONCE} blocking tasks at the same time. */
    Knock(Handshake handshake, Executor workers, Executor lane, Random random) {
        this.handshake = handshake;
        this.workers = workers;
        this.lane = lane;
        this.random = random;
    }

    void start(String id, Collection<LocalOrigin> places, Nearby.Ways ways, Consumer<Ended> listener) {
        stop();
        this.listener = listener;
        dates = false;
        var each = new ArrayList<>(ways.to(places).entrySet());
        if (each.isEmpty()) { end(new Ended(Answer.NOWHERE, null)); return; }
        Collections.shuffle(each, random); // Nobody who floods the network decides which ones are tried.
        waiting.addAll(each.subList(0, Math.min(MOST, each.size())));
        next(id);
    }

    private void next(String id) {
        while (open.size() < AT_ONCE && !waiting.isEmpty()) {
            var one = waiting.remove();
            var way = one.getValue();
            open.add(way);
            Runnable work = () -> {
                Answer answer;
                try { answer = handshake.at(one.getKey(), id, way); } catch (RuntimeException broken) { answer = Answer.NONE; }
                var said = answer;
                lane.execute(() -> answered(id, one.getKey(), way, said));
            };
            try { workers.execute(work); } catch (RejectedExecutionException ending) { open.remove(way); }
        }
        if (open.isEmpty()) end(new Ended(dates ? Answer.DATES : Answer.NONE, null));
    }

    private void answered(String id, LocalOrigin place, DirectLocalSession.Binding way, Answer answer) {
        if (!open.remove(way)) return; // Of an earlier choice.
        way.invalidate();
        dates |= answer == Answer.DATES;
        if (answer == Answer.PASSED) end(new Ended(answer, place)); else next(id);
    }

    private void end(Ended result) {
        var told = listener;
        stop();
        if (told != null) told.accept(result);
    }

    /** At once, and without a word. */
    void stop() {
        listener = null;
        waiting.clear();
        for (var way : open) way.invalidate();
        open.clear();
    }
}
