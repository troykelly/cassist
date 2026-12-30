package app.cassist.android;

import java.io.IOException;
import java.net.ProtocolException;
import java.security.GeneralSecurityException;
import java.security.SecureRandom;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.Semaphore;
import java.util.concurrent.ThreadFactory;
import java.util.concurrent.TimeUnit;
import java.util.function.LongSupplier;
import java.util.function.Supplier;

/**
 * One live connection to the router. All its state belongs to the lane. One thread reads, one writes, and
 * neither ever holds a lock that the lane needs. It never reconnects and never sends a request twice.
 *
 * <p>Built like {@link PlayerLink}, which goes when the screens of the router replace those of the player.
 */
final class RouterLink implements RouterConnection {
    /** All calls come on the lane. */
    interface Events {
        /** The reader has taken a message of the watch. */
        void changed();
        /** A message did not fit. What the reader has is old now: watch again, at most once in 5 seconds. */
        void again();
        /** The engine ended the watch. The connection is still open. */
        void watchEnded(String code);
        /**
         * The connection is gone. Called once, unless close() came first. Open requests end right after it.
         *
         * @param malformed the engine broke the contract
         */
        void lost(boolean malformed);
    }

    enum Outcome {
        DONE,
        /** The engine said no. See {@link RouterWire.Refusal#uncertain()}. */
        REFUSED,
        /** Nobody knows whether it was done: ask with the same requestId. */
        UNKNOWN,
        /** Not a byte was written. */
        NOT_SENT
    }

    /** <code>body</code> only with DONE, <code>refusal</code> only with REFUSED. */
    record Reply(Outcome outcome, Map<String, Object> body, RouterWire.Refusal refusal) {
        @Override public String toString() { return "Reply " + outcome; }
    }

    /** As {@link Player.Opening}. */
    record Opening(CompletableFuture<RouterConnection> link, Runnable cancel) { }

    static final class Opener implements RouterConnection.Connector {
        private final LocalOrigin origin;
        private final String pin, bearer;
        private final Supplier<DirectLocalSession.Binding> binding;
        private final Executor lane;
        private final PlayerLink.Silence silence;
        private final LongSupplier nanos;

        /** The parameters are those of {@link PlayerLink.Opener}. */
        Opener(LocalOrigin origin, String pin, String bearer, Supplier<DirectLocalSession.Binding> binding,
               Executor lane, PlayerLink.Silence silence, LongSupplier nanos) {
            this.origin = origin;
            this.pin = pin;
            this.bearer = bearer;
            this.binding = binding;
            this.lane = lane;
            this.silence = silence;
            this.nanos = nanos;
        }

        /** One attempt. Its future fails with {@link Player.NotConnected}. */
        @Override public Opening open(RouterReader reader, Events events) {
            var result = new CompletableFuture<RouterConnection>();
            var network = binding.get();
            var socket = new WatchSocket(nanos);
            thread("Cassist router").newThread(() -> connect(socket, network, reader, events, result)).start();
            return new Opening(result, () -> socket.abandon(CLOSE_MS));
        }

        private void connect(WatchSocket socket, DirectLocalSession.Binding network, RouterReader reader, Events events,
                             CompletableFuture<RouterConnection> result) {
            Player.NotConnected failure;
            try {
                if (network == null) throw new IOException("No home network");
                socket.openExtended(network, origin, pin, bearer, silence::watch, "Cassist-Router");
                var deadline = socket.expireAfter(RouterWire.REQUEST_MS);
                String hello;
                try { hello = socket.read(); } finally { deadline.cancel(false); }
                if (hello == null) throw new IOException("Closed");
                var link = new RouterLink(socket, PlayerWire.hello(hello), reader, events, lane, nanos);
                lane.execute(() -> result.complete(link));
                link.receive();
                return;
            } catch (WatchSocket.Refused refused) {
                failure = new Player.NotConnected(refused.status == 401 ? Player.Refusal.UNAUTHORIZED
                        : Player.Refusal.UNAVAILABLE, refused.retryAfterMs, false, refused.noAccess);
            } catch (WatchSocket.Unproven unproven) {
                failure = new Player.NotConnected(Player.Refusal.NOT_CONFIRMED, 0);
            } catch (ProtocolException broken) {
                failure = new Player.NotConnected(Player.Refusal.UPDATE_NEEDED, 0);
            } catch (IOException | GeneralSecurityException | RuntimeException lost) {
                failure = new Player.NotConnected(Player.Refusal.UNAVAILABLE, 0);
            }
            socket.close();
            try { lane.execute(() -> result.completeExceptionally(failure)); }
            catch (RejectedExecutionException gone) { /* The app is ending. */ }
        }
    }

    /** Open requests that the engine takes, and one more for a stop. */
    static final int PLACES = 4;
    // The contract allows 24 messages in any second. The rest is room for a stop and for confirmations.
    private static final int PACE = 16;
    /** The engine keeps at most 8 messages on the way without a confirmation, and the answer of the watch. */
    private static final int ON_THE_WAY = 9;
    private static final int MAX_LATE = 64;
    private static final long SECOND = TimeUnit.SECONDS.toNanos(1), LAST_ID = 0xffff_ffffL;
    private static final int CLOSE_MS = 2000;
    private static final ScheduledThreadPoolExecutor TIMERS = new ScheduledThreadPoolExecutor(1, thread("Cassist router deadlines"));
    static { TIMERS.setRemoveOnCancelPolicy(true); }

    /** What becomes of the messages of the watch. */
    private enum Watching {
        /** There is none, so a message of it is a fault. */
        NONE,
        /** A new one was asked for, or a message did not fit: what still comes belongs to the old one. */
        IGNORED,
        LIVE
    }

    private final class Request {
        final boolean watch;
        final CompletableFuture<Reply> result = new CompletableFuture<>();
        long due;
        ScheduledFuture<?> timer;
        /** Its requestId, and whether it is only the question about another one. */
        Object about;
        boolean free;
        Request(boolean watch) { this.watch = watch; }
        void end(Outcome outcome) { result.complete(new Reply(outcome, null, null)); }
    }

    private final WatchSocket socket;
    private final String instance;
    private final RouterReader reader;
    private final Events events;
    private final Executor lane;
    private final LongSupplier nanos;
    private final long greeted;
    private final ExecutorService writer = Executors.newSingleThreadExecutor(thread("Cassist router writer"));
    /** The reading thread waits until the lane has handled a message, so that a flood cannot pile up. */
    private final Semaphore handled = new Semaphore(0);
    private final Map<Long, Request> requests = new HashMap<>();
    private final ArrayDeque<Long> messages = new ArrayDeque<>();
    private final RouterWire.Seen seen = new RouterWire.Seen();
    private final long firstId = new SecureRandom().nextInt(Integer.MAX_VALUE) + 1L;
    private long nextId = firstId;
    private Watching watching = Watching.NONE;
    private long sequence, confirmed;
    private ScheduledFuture<?> confirming;
    private int late;
    private boolean over, ended;
    private CompletableFuture<Void> closing;
    private ScheduledFuture<?> limit;
    /** After close() the reading thread only waits for the end. */
    private volatile boolean leaving;

    private RouterLink(WatchSocket socket, String instance, RouterReader reader, Events events, Executor lane, LongSupplier nanos) {
        this.socket = socket;
        this.instance = instance;
        this.reader = reader;
        this.events = events;
        this.lane = lane;
        this.nanos = nanos;
        greeted = nanos.getAsLong();
    }

    private long sentMs() { return TimeUnit.NANOSECONDS.toMillis(nanos.getAsLong() - greeted); }

    /** A new one after each start of the engine. */
    @Override public String instance() { return instance; }

    /**
     * Begins the watch, or begins it again where the reader can go on. With DONE the reader has taken the answer, whose
     * fields beside the lists, such as <code>right</code>, are in the reply.
     */
    @Override public CompletableFuture<Reply> watch() {
        if (requests.values().stream().anyMatch(one -> one.watch)) throw new IllegalStateException("A watch is being asked for");
        watching = Watching.IGNORED;
        return start("watch", reader.from(), new Request(true));
    }

    /**
     * One request. It never fails: every outcome is a reply. REFUSED with <code>rate_limited</code> comes also from here,
     * without a message, if all places are taken or too much was sent in the last second. A stop always goes.
     */
    @Override public CompletableFuture<Reply> ask(String operation, Map<String, Object> body) {
        // The question about a stop makes nothing silent, so it leaves that place to a real one.
        boolean stop = operation.equals("transport") && "stop".equals(body.get("action")) && !body.containsKey("ask");
        // The question about a request that is still open takes no place; the caller asks once at a time.
        boolean free = body.containsKey("ask") && requests.values().stream().anyMatch(one -> one.about != null && one.about.equals(body.get("requestId")));
        long taken = requests.values().stream().filter(one -> !one.free).count();
        if (!over && (!free && taken >= (stop ? PLACES + 1 : PLACES) || !stop && busy()))
            return CompletableFuture.completedFuture(new Reply(Outcome.REFUSED, null, new RouterWire.Refusal("rate_limited", -1, null, null, 1000)));
        var request = new Request(false);
        request.free = free;
        request.about = body.get("requestId");
        return start(operation, body, request);
    }

    /** For good. Completes when the engine has ended the connection too, or after 2 seconds. */
    @Override public CompletableFuture<Void> close() {
        if (closing != null) return closing;
        closing = new CompletableFuture<>();
        if (ended) closing.complete(null);
        else if (!over) { // otherwise the reading thread is about to end
            var open = finish();
            leaving = true;
            limit = socket.expireAfter(CLOSE_MS);
            writer.execute(socket::goodbye);
            writer.shutdown();
            for (var request : open) request.end(Outcome.UNKNOWN);
        }
        return closing;
    }

    // Outgoing

    private CompletableFuture<Reply> start(String operation, Map<String, Object> body, Request request) {
        long id = nextId;
        // A request confirms what was read of the watch, so no message of its own is needed for that.
        long read = watching == Watching.LIVE ? seen.take() : -1;
        String text = over || id > LAST_ID ? null : RouterWire.request(id, operation, RouterWire.REQUEST_MS, sentMs(), read, body);
        if (text == null || !send(text)) {
            if (read >= 0) confirm(read);
            request.end(Outcome.NOT_SENT);
            return request.result;
        }
        if (read >= 0) confirmed = read;
        nextId++;
        long wait = TimeUnit.MILLISECONDS.toNanos(RouterWire.REQUEST_MS);
        request.due = nanos.getAsLong() + wait;
        requests.put(id, request);
        request.timer = later(wait, () -> { if (requests.get(id) == request) expire(id); });
        return request.result;
    }

    private void expire(long id) {
        var request = take(id);
        // The late answer of a watch would begin one that nobody knows of.
        if (request.watch) lose(false);
        request.end(Outcome.UNKNOWN);
    }

    private Request take(long id) {
        var request = requests.remove(id);
        request.timer.cancel(false);
        return request;
    }

    private void confirm(long read) {
        if (send(RouterWire.ack(read, sentMs()))) confirmed = read;
    }

    /** At once after 4 messages, otherwise a second after the first that is not confirmed. */
    private void confirmSoon() {
        if (seen.now()) {
            if (confirming != null) confirming.cancel(false);
            confirming = null;
            confirm(seen.take());
        } else if (confirming == null) confirming = later(TimeUnit.MILLISECONDS.toNanos(RouterWire.Seen.WAIT_MS), () -> {
            confirming = null;
            long read = watching == Watching.LIVE ? seen.take() : -1;
            if (read >= 0) confirm(read);
        });
    }

    /** True means that bytes may leave from now on. */
    private boolean send(String text) {
        if (over || !socket.isOpen()) return false;
        try {
            writer.execute(() -> {
                try { socket.sendText(text); } catch (IOException lost) { socket.close(); /* The reading thread notices. */ }
            });
        } catch (RejectedExecutionException ended) { return false; }
        messages.addLast(nanos.getAsLong());
        if (messages.size() > PACE) messages.removeFirst();
        return true;
    }

    private boolean busy() { return messages.size() == PACE && nanos.getAsLong() - messages.getFirst() < SECOND; }

    private ScheduledFuture<?> later(long nanos, Runnable work) {
        return TIMERS.schedule(() -> {
            try { lane.execute(() -> { if (!over) work.run(); }); } catch (RejectedExecutionException gone) { socket.close(); }
        }, nanos, TimeUnit.NANOSECONDS);
    }

    // Incoming

    private void receive() {
        boolean broken = false;
        try {
            for (String raw; (raw = socket.read()) != null;) {
                if (leaving) continue;
                long received = nanos.getAsLong();
                var message = RouterWire.message(raw);
                lane.execute(() -> {
                    try { if (!over) handle(message, received); }
                    catch (IOException | RuntimeException failed) { lose(failed instanceof ProtocolException); }
                    finally { handled.release(); }
                });
                handled.acquire();
            }
        } catch (ProtocolException malformed) {
            broken = true;
        } catch (IOException | RuntimeException ended) {
            // Lost, or the app is ending: the connection is of no use any more.
        } catch (InterruptedException stopped) { Thread.currentThread().interrupt(); }
        if (leaving) socket.drain();
        socket.close();
        boolean malformed = broken;
        try { lane.execute(() -> end(malformed)); } catch (RejectedExecutionException gone) { writer.shutdown(); }
    }

    private void handle(RouterWire.Message message, long received) throws IOException {
        if (message instanceof RouterWire.Result result) answer(result.id(), result.body(), null, received);
        else if (message instanceof RouterWire.Failure failure) answer(failure.id(), null, failure.refusal(), received);
        else if (message instanceof RouterWire.End end) {
            if (watching == Watching.NONE) throw WatchJson.bad();
            // One that comes while a new watch is being asked for belongs to the old one.
            if (requests.values().stream().anyMatch(one -> one.watch)) return;
            watching = Watching.NONE;
            events.watchEnded(end.code());
        } else if (message instanceof RouterWire.Event event) {
            if (watching == Watching.NONE) throw WatchJson.bad();
            if (watching == Watching.IGNORED) return;
            // It never has more on the way than it may: that bounds what a faulty engine can send.
            if (event.sequence() - confirmed > ON_THE_WAY) throw WatchJson.bad();
            try { reader.take(event.body()); } catch (RouterReader.Again unfit) { unfit(); return; }
            sequence = event.sequence();
            seen.read(sequence);
            events.changed();
            // The callback may have asked for something, which confirmed it, or have ended all this.
            if (watching == Watching.LIVE && seen.waits()) confirmSoon();
        }
    }

    private void answer(long id, Map<String, Object> body, RouterWire.Refusal refusal, long received) throws IOException {
        var request = requests.get(id);
        if (request == null) { // A late answer is ignored; one to nothing is a fault.
            if (id < firstId || id >= nextId || ++late > MAX_LATE) throw WatchJson.bad();
            return;
        }
        // The timer stands still while the phone sleeps.
        if (received - request.due >= 0) { expire(id); return; }
        if (request.watch && body != null) {
            if (!instance.equals(body.get("engineInstance"))) throw WatchJson.bad();
            WatchJson.number(body.get("sequence"), 0, 0);
            try { reader.begin(body); } catch (RouterReader.Again unfit) {
                take(id);
                unfit();
                request.end(Outcome.UNKNOWN);
                return;
            }
            watching = Watching.LIVE;
            sequence = 0;
            confirmed = 0;
            seen.begin();
            confirmSoon();
        } else if (request.watch) watching = Watching.NONE;
        take(id);
        request.result.complete(refusal == null ? new Reply(Outcome.DONE, body, null) : new Reply(Outcome.REFUSED, null, refusal));
    }

    private void unfit() {
        watching = Watching.IGNORED;
        events.again();
    }

    // The end

    private ArrayList<Request> finish() {
        over = true;
        watching = Watching.NONE;
        if (confirming != null) confirming.cancel(false);
        var open = new ArrayList<Request>();
        for (long id : new ArrayList<>(requests.keySet())) open.add(take(id));
        return open;
    }

    private void end(boolean malformed) {
        ended = true;
        lose(malformed);
        if (limit != null) limit.cancel(false);
        if (closing != null) closing.complete(null);
    }

    private void lose(boolean malformed) {
        socket.close();
        if (over) return;
        var open = finish();
        writer.shutdown();
        events.lost(malformed);
        for (var request : open) request.end(Outcome.UNKNOWN);
    }

    private static ThreadFactory thread(String name) {
        return task -> {
            var thread = new Thread(task, name);
            thread.setDaemon(true);
            return thread;
        };
    }
}
