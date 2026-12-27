package app.cassist.android;

import java.io.IOException;
import java.net.ProtocolException;
import java.net.Socket;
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
 * One live connection to the player. All its state belongs to the lane. One thread reads,
 * one writes, and neither ever holds a lock that the lane needs.
 */
final class PlayerLink implements Player.Link {
    /** Lets the kernel notice a player that vanished: see "Connections and vanished clients". */
    interface Silence {
        /** False if this system cannot do it. Then the player's extension must not be offered. */
        boolean watch(Socket socket);
    }

    static final class Opener implements Player.Opener {
        private final LocalOrigin origin;
        private final String pin, bearer;
        private final Supplier<DirectLocalSession.Binding> binding;
        private final Executor lane;
        private final Silence silence;
        private final LongSupplier nanos;

        /**
         * @param binding gives the current home network, or null while there is none
         * @param nanos the monotonic clock that also {@link PlayerRuntime} has. On Android it must count
         *              while the phone sleeps, which System.nanoTime() does not
         */
        Opener(LocalOrigin origin, String pin, String bearer, Supplier<DirectLocalSession.Binding> binding,
               Executor lane, Silence silence, LongSupplier nanos) {
            this.origin = origin;
            this.pin = pin;
            this.bearer = bearer;
            this.binding = binding;
            this.lane = lane;
            this.silence = silence;
            this.nanos = nanos;
        }

        @Override public Player.Opening open(Player.Events events) {
            var result = new CompletableFuture<Player.Link>();
            var network = binding.get();
            var socket = new WatchSocket(nanos);
            thread("Cassist player").newThread(() -> connect(socket, network, events, result)).start();
            return new Player.Opening(result, () -> socket.abandon(CLOSE_MS));
        }

        private void connect(WatchSocket socket, DirectLocalSession.Binding network, Player.Events events,
                             CompletableFuture<Player.Link> result) {
            Player.NotConnected failure;
            try {
                if (network == null) throw new IOException("No home network");
                socket.openPlayer(network, origin, pin, bearer, silence::watch);
                var deadline = socket.expireAfter(PlayerWire.REQUEST_MS);
                String hello;
                try { hello = socket.read(); } finally { deadline.cancel(false); }
                if (hello == null) throw new IOException("Closed");
                var link = new PlayerLink(socket, PlayerWire.hello(hello), events, lane, nanos);
                lane.execute(() -> result.complete(link));
                link.receive();
                return;
            } catch (WatchSocket.Refused refused) {
                failure = new Player.NotConnected(refused.status == 401 ? Player.Refusal.UNAUTHORIZED
                        : Player.Refusal.UNAVAILABLE, refused.retryAfterMs);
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

    // The contract allows a client 16 browse requests and 24 messages in any second. The rest is
    // room for what must go at once: a stop, a new watch and acknowledgements.
    private static final int PACE_BROWSES = 12, PACE_MESSAGES = 16;
    private static final long SECOND = TimeUnit.SECONDS.toNanos(1);
    // Messages that answer no open request. The engine sends at most one event each second.
    private static final int MAX_UNASKED = 64;
    private static final long UNASKED_NANOS = 10 * SECOND;
    private static final int CLOSE_MS = 2000;
    private static final long LAST_ID = 0xffff_ffffL;
    private static final ScheduledThreadPoolExecutor TIMERS = new ScheduledThreadPoolExecutor(1, thread("Cassist player deadlines"));
    static { TIMERS.setRemoveOnCancelPolicy(true); }

    private enum Slot { WATCH, BROWSE, COMMAND, STOP }

    private abstract static class Request {
        final Slot slot;
        final String operation;
        long due;
        ScheduledFuture<?> timer;
        Request(Slot slot, String operation) { this.slot = slot; this.operation = operation; }
        /** Throws if the body breaks the contract. The request is still open then. */
        abstract Runnable result(Object body, long receivedNanos) throws IOException;
        abstract void failed(String code, long retryAfterMs);
        abstract void lost();
        abstract void expired();
    }

    private final WatchSocket socket;
    private final String instance;
    private final Player.Events events;
    private final Executor lane;
    private final LongSupplier nanos;
    private final ExecutorService writer = Executors.newSingleThreadExecutor(thread("Cassist player writer"));
    /** The reader waits until the lane has handled a message, so that a flood cannot pile up. */
    private final Semaphore handled = new Semaphore(0);
    private final Map<Long, Request> requests = new HashMap<>();
    private final Map<Slot, Request> slots = new HashMap<>();
    private final ArrayDeque<Long> messages = new ArrayDeque<>(), browses = new ArrayDeque<>(), unasked = new ArrayDeque<>();
    /** Events of these can still be on their way. */
    private final ArrayDeque<String> retired = new ArrayDeque<>();
    private final long firstId = new SecureRandom().nextInt(Integer.MAX_VALUE) + 1L;
    private long nextId = firstId;
    private String watch;
    private long sequence;
    private Browsing browsing;
    private boolean over;
    private CompletableFuture<Void> closing;
    private ScheduledFuture<?> limit;
    /** The reader has ended, and with it the connection. */
    private boolean ended;
    /** After close() the reader only waits for the end. */
    private volatile boolean leaving;

    private PlayerLink(WatchSocket socket, String instance, Player.Events events, Executor lane, LongSupplier nanos) {
        this.socket = socket;
        this.instance = instance;
        this.events = events;
        this.lane = lane;
        this.nanos = nanos;
    }

    @Override public String instance() { return instance; }

    @Override public CompletableFuture<Player.Snapshot> watch() {
        free(Slot.WATCH);
        closeWatch();
        var result = new CompletableFuture<Player.Snapshot>();
        boolean sent = start(new Request(Slot.WATCH, PlayerWire.WATCH) {
            @Override Runnable result(Object body, long receivedNanos) throws IOException {
                var start = PlayerWire.watchStart(body, receivedNanos);
                return () -> {
                    watch = start.watch();
                    sequence = 0;
                    result.complete(start.snapshot());
                    if (start.watch().equals(watch)) send(PlayerWire.ack(watch, 0));
                };
            }
            @Override void failed(String code, long retryAfterMs) { result.completeExceptionally(new Player.RequestFailed(code, retryAfterMs)); }
            @Override void lost() { failed("lost", 0); }
            // Its late result would start a watch that nobody knows of.
            @Override void expired() { lose(false); lost(); }
        }, "{}", nanos.getAsLong() + TimeUnit.MILLISECONDS.toNanos(PlayerWire.REQUEST_MS));
        if (!sent) result.completeExceptionally(new Player.RequestFailed("lost", 0));
        return result;
    }

    @Override public CompletableFuture<Player.Reply> command(Player.Command command) {
        var refused = PlayerWire.refused(command);
        if (refused != null) return CompletableFuture.completedFuture(refused);
        boolean stop = command.kind() == Player.Kind.STOP;
        var slot = stop ? Slot.STOP : Slot.COMMAND;
        free(slot);
        // Not sent, but the same as if the engine had refused it. A stop is always sent.
        if (!stop && !over && delay(messages, PACE_MESSAGES) > 0)
            return CompletableFuture.completedFuture(new Player.Reply(Player.Outcome.ERROR, "rate_limited"));
        var result = new CompletableFuture<Player.Reply>();
        boolean sent = start(new Request(slot, PlayerWire.COMMAND) {
            @Override Runnable result(Object body, long receivedNanos) throws IOException {
                var reply = PlayerWire.reply(body);
                return () -> result.complete(reply);
            }
            @Override void failed(String code, long retryAfterMs) { result.complete(new Player.Reply(Player.Outcome.ERROR, code)); }
            @Override void lost() { result.complete(new Player.Reply(Player.Outcome.UNKNOWN, null)); }
            @Override void expired() { lost(); }
        }, PlayerWire.body(command), nanos.getAsLong() + TimeUnit.MILLISECONDS.toNanos(PlayerWire.REQUEST_MS));
        if (!sent) result.complete(new Player.Reply(Player.Outcome.NOT_SENT, null));
        return result;
    }

    @Override public CompletableFuture<Player.Page> browse(String id, String cursor) {
        if (id == null && cursor != null) throw new IllegalArgumentException("A cursor needs its folder");
        if (browsing != null) throw new IllegalStateException("A browse is open");
        var next = new Browsing(id, cursor);
        if (id != null && !PlayerWire.id(id)) next.end(new Player.RequestFailed("not_found", 0));
        else if (cursor != null && !PlayerWire.id(cursor)) next.end(new Player.RequestFailed("cursor_expired", 0));
        else {
            browsing = next;
            next.turn(nanos.getAsLong(), new Player.RequestFailed("deadline_exceeded", 0));
        }
        return next.result;
    }

    /** One page. It may wait for its turn, and is asked for once more if the engine wants a pause. */
    private final class Browsing {
        final String id, cursor;
        final long due = nanos.getAsLong() + TimeUnit.MILLISECONDS.toNanos(PlayerWire.REQUEST_MS);
        final CompletableFuture<Player.Page> result = new CompletableFuture<>();
        ScheduledFuture<?> waiting;
        boolean repeated;

        Browsing(String id, String cursor) { this.id = id; this.cursor = cursor; }

        void end(Player.RequestFailed failure) {
            if (browsing == this) browsing = null;
            if (waiting != null) waiting.cancel(false);
            result.completeExceptionally(failure);
        }

        /** Sends when it may; ends with <code>failure</code> if that is too late. */
        void turn(long earliest, Player.RequestFailed failure) {
            if (browsing != this) return;
            if (over) { end(new Player.RequestFailed("lost", 0)); return; } // No timer runs any more.
            long now = nanos.getAsLong();
            long delay = Math.max(earliest - now, Math.max(delay(messages, PACE_MESSAGES), delay(browses, PACE_BROWSES)));
            if (now + delay - due >= 0) end(failure);
            else if (delay > 0) waiting = later(delay, () -> turn(earliest, failure));
            else send();
        }

        private void send() {
            boolean sent = start(new Request(Slot.BROWSE, PlayerWire.BROWSE) {
                @Override Runnable result(Object body, long receivedNanos) throws IOException {
                    var page = PlayerWire.page(body, id);
                    return () -> { browsing = null; result.complete(page); };
                }
                @Override void failed(String code, long retryAfterMs) {
                    var failure = new Player.RequestFailed(code, retryAfterMs);
                    if (repeated || !code.equals("rate_limited")) { end(failure); return; }
                    // Such a refusal keeps the list that the cursor belongs to.
                    repeated = true;
                    turn(nanos.getAsLong() + TimeUnit.MILLISECONDS.toNanos(retryAfterMs), failure);
                }
                @Override void lost() { end(new Player.RequestFailed("lost", 0)); }
                @Override void expired() { end(new Player.RequestFailed("deadline_exceeded", 0)); }
            }, PlayerWire.body(id, cursor), due);
            if (sent) note(browses, PACE_BROWSES);
            else end(new Player.RequestFailed("lost", 0));
        }
    }

    @Override public CompletableFuture<Void> close() {
        if (closing != null) return closing;
        closing = new CompletableFuture<>();
        if (ended) closing.complete(null);
        else if (!over) { // otherwise the reader is about to end
            var open = finish();
            leaving = true;
            // A silent engine or a writer that is stuck must not keep the socket.
            limit = socket.expireAfter(CLOSE_MS);
            writer.execute(socket::goodbye);
            writer.shutdown();
            for (var request : open) request.lost();
        }
        return closing;
    }

    // Requests

    private void free(Slot slot) { if (slots.containsKey(slot)) throw new IllegalStateException("Such a request is open"); }

    /** False if nothing was handed to the writer. */
    private boolean start(Request request, String body, long due) {
        long id = nextId, left = due - nanos.getAsLong();
        if (id > LAST_ID || !send(PlayerWire.request(id, request.operation, TimeUnit.NANOSECONDS.toMillis(left), body))) return false;
        nextId++;
        request.due = due;
        requests.put(id, request);
        slots.put(request.slot, request);
        request.timer = later(left, () -> { if (requests.get(id) == request) { take(id); request.expired(); } });
        return true;
    }

    private Request take(long id) {
        var request = requests.remove(id);
        slots.remove(request.slot);
        request.timer.cancel(false);
        return request;
    }

    /** True means that bytes may leave from now on. */
    private boolean send(String text) {
        if (over || !socket.isOpen()) return false;
        try {
            writer.execute(() -> {
                try { socket.sendText(text); } catch (IOException lost) { socket.close(); /* The reader notices. */ }
            });
        } catch (RejectedExecutionException ended) { return false; }
        note(messages, PACE_MESSAGES);
        return true;
    }

    private void closeWatch() {
        if (watch == null) return;
        send(PlayerWire.close(watch));
        retire();
    }

    private void retire() {
        retired.addLast(watch);
        if (retired.size() > 4) retired.removeFirst();
        watch = null;
    }

    private void note(ArrayDeque<Long> times, int limit) {
        times.addLast(nanos.getAsLong());
        if (times.size() > limit) times.removeFirst();
    }

    /** How long until fewer than <code>limit</code> were sent in one second. */
    private long delay(ArrayDeque<Long> times, int limit) {
        return times.size() < limit ? 0 : Math.max(0, times.getFirst() + SECOND - nanos.getAsLong());
    }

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
                var message = PlayerWire.message(raw, received);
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

    private void handle(PlayerWire.Message message, long received) throws IOException {
        long id = message instanceof PlayerWire.Result result ? result.id()
                : message instanceof PlayerWire.Failure failure ? failure.id() : 0;
        var request = requests.get(id);
        if (request == null) {
            long now = nanos.getAsLong();
            if (unasked.size() == MAX_UNASKED && now - unasked.removeFirst() < UNASKED_NANOS) throw PlayerWire.malformed();
            unasked.addLast(now);
        }
        if (id != 0) {
            // A late reply is ignored; a reply to nothing is a fault.
            if (request == null) { if (id < firstId || id >= nextId) throw PlayerWire.malformed(); }
            // The timer stands still while the phone sleeps.
            else if (received - request.due >= 0) { take(id); request.expired(); }
            else if (message instanceof PlayerWire.Result result) {
                var done = request.result(result.body(), received);
                take(id);
                done.run();
            } else if (message instanceof PlayerWire.Failure failure) {
                PlayerWire.possible(request.operation, failure);
                take(id);
                request.failed(failure.code(), failure.retryAfterMs());
            }
            return;
        }
        String about = message instanceof PlayerWire.Event event ? event.watch() : ((PlayerWire.End) message).watch();
        if (retired.contains(about)) return;
        if (!about.equals(watch)) throw PlayerWire.malformed();
        if (message instanceof PlayerWire.End end) {
            retire();
            events.watchEnded(end.code());
        } else if (message instanceof PlayerWire.Event event && event.sequence() > sequence) {
            if (event.sequence() != sequence + 1) throw PlayerWire.malformed();
            sequence = event.sequence();
            events.snapshot(event.snapshot());
            // The callback may have closed this watch.
            if (about.equals(watch)) send(PlayerWire.ack(about, event.sequence()));
        }
    }

    // The end

    private ArrayList<Request> finish() {
        over = true;
        watch = null;
        var open = new ArrayList<Request>();
        for (long id : new ArrayList<>(requests.keySet())) open.add(take(id));
        // A browse that waits for its turn has no request yet.
        if (browsing != null && browsing.waiting != null && open.stream().noneMatch(one -> one.slot == Slot.BROWSE)) {
            var waiting = browsing;
            open.add(new Request(Slot.BROWSE, PlayerWire.BROWSE) {
                @Override Runnable result(Object body, long receivedNanos) { throw new IllegalStateException(); }
                @Override void failed(String code, long retryAfterMs) { throw new IllegalStateException(); }
                @Override void lost() { waiting.end(new Player.RequestFailed("lost", 0)); }
                @Override void expired() { lost(); }
            });
        }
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
        for (var request : open) request.lost();
    }

    private static ThreadFactory thread(String name) {
        return task -> {
            var thread = new Thread(task, name);
            thread.setDaemon(true);
            return thread;
        };
    }
}
