package app.cassist.android;

import app.cassist.android.RouterLink.Outcome;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.TimeUnit;

/**
 * Keeps a paired phone connected to the router while somebody looks, and brings each wish of a person to a certain end.
 * Everything runs on one lane; time and chance come from outside.
 *
 * <p>The pauses are those of "Reconnection" in api/app-wire/local-player.md. Only the engine says that a pairing has
 * ended, and only our own check says that this is another engine. A connection that is closed early says nothing.
 */
final class RouterSession {
    enum Access {
        /** The first attempt since the app was opened, or since the person asked for one. */
        CONNECTING,
        LIVE,
        /** It is lost, and the app comes back by itself. What is shown is old. */
        WAITING,
        /** This pairing has never worked yet, so only the person tries again. */
        NO_ANSWER,
        /** The engine no longer knows this phone. */
        UNKNOWN_PHONE,
        NOT_CONFIRMED,
        UPDATE_NEEDED
    }

    interface Observer {
        /** Something that a screen shows is different. */
        void changed();
        /** This pairing has worked. Called once. */
        void wasLive();
    }

    /** How a wish ended. <code>reply</code> has the answer after DONE, <code>refusal</code> the reason after REFUSED. */
    record Ended(RouterAction.Step step, Map<String, Object> reply, RouterWire.Refusal refusal) {
        @Override public String toString() { return "Ended " + step; }
    }

    private static final long[] PAUSES_MS = {2_000, 4_000, 8_000, 16_000, 32_000, 60_000};
    private static final long STEADY_MS = 60_000, AGAIN_MS = 5_000, LONGEST_AGAIN_MS = 30_000, EARLY_MS = 2_000, SILENT_MS = 2_000, UPDATE_MS = 15 * 60_000,
            LONGEST_MS = TimeUnit.DAYS.toMillis(365);

    private final RouterConnection.Connector connector;
    private final PlayerRuntime.Around around;
    private final Observer observer;
    private final RouterReader reader = new RouterReader();
    private final List<Wish> wishes = new ArrayList<>();
    private Access access = Access.CONNECTING;
    private String right, noAccess;
    private boolean started, watched;
    /** The person was told why, and it tries on by itself all the same. */
    private boolean goesOn;
    private RouterConnection link;
    private Now events;
    private Runnable opening;
    private CompletableFuture<Void> closing;
    private int failures, ends;
    private Long engineNotBefore, lastEarly, lastBegun;
    /** UPDATE_NEEDED, but it tries again then: the engine may be updated by that time. */
    private Long updateAt;
    /** The engine broke the contract, and no watch has been live for a minute since. */
    private boolean misread;
    private Runnable pause = () -> { }, steady = () -> { };

    RouterSession(RouterConnection.Connector connector, PlayerRuntime.Around around, Observer observer, boolean wasLive) {
        this.connector = connector;
        this.around = around;
        this.observer = observer;
        watched = wasLive;
    }

    Access access() { return access; }
    /** What this phone may do: view, control or setup; null while nobody has said it. */
    String right() { return right; }
    /** The engine answers and knows this phone, but it has no access for now: the word for the reason. Else null. */
    String noAccess() { return noAccess; }
    /** The lists. With any other access than LIVE they are what was seen last. */
    RouterReader seen() { return reader; }

    /** Somebody looks. */
    void start() {
        if (started) return;
        started = true;
        if (updateAt != null) pause = later(Math.max(0, TimeUnit.NANOSECONDS.toMillis(updateAt - now()) + 1), this::attempt);
        else if (access == Access.CONNECTING || access == Access.WAITING || goesOn) attemptWhenAllowed();
    }

    /** Nobody looks any more. Leaves no timer, and soon no connection. */
    void stop() {
        if (!started) return;
        started = false;
        pause.run();
        steady.run();
        if (opening != null) {
            events = null;
            opening.run();
            opening = null;
        }
        dropLink();
        connector.rest();
        if (access == Access.LIVE || access == Access.WAITING) access = Access.CONNECTING;
        for (var wish : List.copyOf(wishes)) wish.end(wish.action.now(null, now()) == RouterAction.Step.SEND && !wish.sent
                ? RouterAction.Step.NOT_DONE : RouterAction.Step.UNSURE);
    }

    /** "Try again". It skips our own pause, but never the time that the engine asked for. */
    void retry() {
        if (!started || opening != null || link != null && access != Access.WAITING) return;
        if (access == Access.WAITING) {
            if (lastEarly != null && now() - lastEarly < nanos(EARLY_MS)) return;
            lastEarly = now();
        } else if (access != Access.CONNECTING) access = Access.CONNECTING;
        connector.person();
        goesOn = false;
        attemptWhenAllowed();
        observer.changed();
    }

    /** Sends a wish of a person, and settles it. The future always completes, on the lane. */
    CompletableFuture<Ended> act(String operation, Map<String, Object> wish) {
        return act(operation, wish, RouterIntent.Scope.NONE);
    }

    /** Include affected players and rooms not named directly (e.g. rooms reached through a group or bus). */
    CompletableFuture<Ended> act(String operation, Map<String, Object> wish, RouterIntent.Scope extra) {
        return actWithIntent(operation, wish, RouterIntent.direct(operation, wish, extra));
    }

    /** Complex writes need the caller's full scope and effect, including which targets would start, move or rise. */
    CompletableFuture<Ended> apply(Map<String, Object> wish, RouterIntent intent) {
        if (intent == null || wish.containsKey("check") || wish.containsKey("ask"))
            throw new IllegalArgumentException("Expected a scoped router write");
        return actWithIntent("apply", wish, intent);
    }

    private CompletableFuture<Ended> actWithIntent(String operation, Map<String, Object> wish, RouterIntent intent) {
        if (operation.equals("apply") && intent == null && !wish.containsKey("check"))
            throw new IllegalArgumentException("Router changes require intent");
        var older = overtake(intent);
        var done = new CompletableFuture<Ended>();
        if (link == null || access != Access.LIVE) {
            done.complete(new Ended(RouterAction.Step.NOT_DONE, null, null));
        } else {
            var next = new Wish(new RouterAction(operation, wish, link.instance(), now()), done, intent);
            wishes.add(next);
            next.go();
        }
        for (var one : older) one.dropIfUnsent();
        return done;
    }

    /** A step of a slider: only the newest counts, so it has no id and is never sent again. */
    void slide(String operation, Map<String, Object> value) { slide(operation, value, RouterIntent.Scope.NONE); }

    void slide(String operation, Map<String, Object> value, RouterIntent.Scope extra) {
        var intent = RouterIntent.direct(operation, value, extra);
        if (!operation.equals("output") || intent == null || value.containsKey("from") || value.containsKey("expect"))
            throw new IllegalArgumentException("Expected an absolute slider volume");
        var older = overtake(intent);
        if (link != null && access == Access.LIVE) link.ask(operation, value);
        for (var one : older) one.dropIfUnsent();
    }

    private List<Wish> overtake(RouterIntent newer) {
        if (newer == null || wishes.isEmpty()) return List.of();
        var older = List.copyOf(wishes);
        for (var one : older) if (one.intent != null && one.intent.overtakenBy(newer)) one.action.overtake();
        return older;
    }

    // Wishes

    private final class Wish {
        final RouterAction action;
        final CompletableFuture<Ended> done;
        final RouterIntent intent;
        /** The wish itself and the question about it: at most one of each is open. */
        boolean sent, trying, asking;
        /** The next message has its time. */
        boolean planned;
        RouterConnection way;
        Runnable timer = () -> { };
        Wish(RouterAction action, CompletableFuture<Ended> done, RouterIntent intent) {
            this.action = action;
            this.done = done;
            this.intent = intent;
        }

        private boolean dropIfUnsent() {
            if (!done.isDone() && !trying && !asking && action.overtakenBeforeSending()) {
                end(RouterAction.Step.NOT_DONE);
                return true;
            }
            return false;
        }

        /** The connection is live, perhaps a new one. */
        void go() { if (!trying && !asking && !done.isDone() && !(planned && way == link)) step(); }

        private void plan(long millis) {
            timer.run();
            planned = true;
            timer = later(millis, this::step);
        }

        /** Does what the time and the connection allow now. */
        private void step() {
            if (dropIfUnsent()) return;
            timer.run();
            planned = false;
            var on = link != null && access == Access.LIVE ? link : null;
            var step = action.now(on == null ? null : on.instance(), now());
            if (step != RouterAction.Step.SEND) { end(step); return; }
            if (on == null) { timer = later(1000, this::step); return; } // So that it ends in time without a connection too.
            if (way != on) action.newConnection();
            way = on;
            sent = true;
            var body = action.body(now());
            boolean question = body.containsKey("ask");
            if (question) asking = true;
            else {
                trying = true;
                if (action.canAsk()) timer = later(SILENT_MS, () -> { action.silent(); step(); });
            }
            on.ask(action.operation, body).thenAccept(reply -> {
                if (question) asking = false; else trying = false;
                if (!done.isDone()) heard(reply, question);
            });
        }

        private void heard(RouterLink.Reply reply, boolean question) {
            // The wish itself is still open. Its own answer says more than a refusal, which can be about the question.
            if (question && trying && reply.refusal() != null && !aboutTheWish(reply.refusal())) return;
            var then = action.reply(reply, question, now());
            if (then != RouterAction.Step.SEND) { end(then); return; }
            if (dropIfUnsent()) return;
            // The link gave up on the wish, and the question goes on as it would.
            if (!question && (asking || planned && reply.refusal() == null)) return;
            plan(action.waitMillis());
        }

        private static boolean aboutTheWish(RouterWire.Refusal refusal) {
            return refusal.uncertain() || switch (refusal.code()) {
                case "still_working", "not_received", "rate_limited" -> true;
                default -> false;
            };
        }

        void end(RouterAction.Step step) {
            timer.run();
            wishes.remove(this);
            done.complete(new Ended(step, action.answer(), step == RouterAction.Step.REFUSED ? action.refusal() : null));
        }
    }

    // The connection

    private void attemptWhenAllowed() {
        pause.run();
        updateAt = null;
        long left = engineNotBefore == null ? 0 : engineNotBefore - now();
        if (left > 0) {
            access = Access.WAITING;
            pause = later(TimeUnit.NANOSECONDS.toMillis(left) + 1, this::attempt);
        } else attempt();
    }

    private void attempt() {
        if (link != null) { begin(); return; }
        if (opening != null || closing != null) return; // The end of the old one goes on: a phone has one connection.
        updateAt = null;
        var mine = events = new Now();
        RouterLink.Opening attempt;
        try { attempt = connector.open(reader, mine); }
        catch (RuntimeException broken) { failed(null); return; }
        opening = attempt.cancel();
        attempt.link().whenComplete((opened, error) -> {
            if (events != mine) { // stop() came first.
                if (opened != null) close(opened);
                return;
            }
            opening = null;
            if (error != null) { failed(error instanceof CompletionException && error.getCause() != null ? error.getCause() : error); return; }
            link = opened;
            begin();
        });
    }

    /** Begins the watch, where the reader can go on if this is the same start of the engine. */
    private void begin() {
        var on = link;
        lastBegun = now();
        on.watch().thenAccept(reply -> {
            if (link != on) return;
            if (reply.outcome() == Outcome.DONE) { live(reply.body()); return; }
            if (reply.outcome() == Outcome.REFUSED && !reply.refusal().uncertain() && !reply.refusal().code().equals("rate_limited")) {
                // `forbidden` and `not_found`: the right was taken away. Anything else does not follow the contract.
                boolean known = reply.refusal().code().equals("forbidden") || reply.refusal().code().equals("not_found");
                if (known) end(Access.UNKNOWN_PHONE); else cannotRead(false);
                return;
            }
            if (reply.refusal() != null) askedToWait(reply.refusal().retryAfterMs());
            waitAndComeBack();
        });
    }

    private void live(Map<String, Object> answer) {
        access = Access.LIVE;
        noAccess = null;
        goesOn = false;
        right = answer.get("right") instanceof String text ? text : null;
        engineNotBefore = null;
        steady.run();
        steady = later(STEADY_MS, () -> { failures = ends = 0; misread = false; });
        if (!watched) {
            watched = true;
            observer.wasLive();
        }
        for (var wish : List.copyOf(wishes)) wish.go();
        observer.changed();
    }

    private void failed(Throwable error) {
        noAccess = error instanceof Player.NotConnected said ? said.noAccess : null;
        if (error instanceof Player.NotConnected refused) switch (refused.refusal) {
            case UNAUTHORIZED: end(Access.UNKNOWN_PHONE, refused.goesOn); return;
            case NOT_CONFIRMED: end(Access.NOT_CONFIRMED, refused.goesOn); return;
            case UPDATE_NEEDED: end(Access.UPDATE_NEEDED, refused.goesOn); return;
            default: askedToWait(refused.retryAfterMs);
        }
        waitAndComeBack();
    }

    private void waitAndComeBack() {
        dropLink();
        steady.run();
        if (goesOn) { comeBack(); return; } // What the person was told stays until something works.
        if (!watched) {
            access = Access.NO_ANSWER;
        } else {
            access = Access.WAITING;
            comeBack();
        }
        observer.changed();
    }

    private void comeBack() {
        long asked = engineNotBefore == null ? 0 : Math.max(0, TimeUnit.NANOSECONDS.toMillis(engineNotBefore - now()));
        long wait = Math.max(PAUSES_MS[Math.min(failures, PAUSES_MS.length - 1)], asked);
        failures++;
        pause.run();
        pause = later((long) (wait * (1 + around.chance().getAsDouble() * 0.5)), this::attempt);
    }

    private void askedToWait(long millis) {
        if (millis <= 0) return;
        long until = now() + nanos(Math.min(millis, LONGEST_MS));
        if (engineNotBefore == null || until - engineNotBefore > 0) engineNotBefore = until;
    }

    /**
     * The engine broke the contract. Once, that can be a mishap. If it comes again, or before the watch was live, trying
     * again soon does not help.
     */
    private void cannotRead(boolean wasLive) {
        boolean again = misread || !wasLive;
        misread = true;
        reader.forget(); // Use nothing of what it said.
        if (!again) { waitAndComeBack(); return; }
        end(Access.UPDATE_NEEDED);
        if (!watched) return; // It has never worked, so only the person tries again.
        long wait = (long) (UPDATE_MS * (1 + around.chance().getAsDouble() * 0.5));
        updateAt = now() + nanos(wait);
        pause = later(wait, this::attempt);
    }

    /** Until the person acts. Nothing of this engine is shown any more. */
    private void end(Access why) { end(why, false); }

    /** With <code>on</code> it looks on by itself: the paired engine may be at another address. */
    private void end(Access why, boolean on) {
        pause.run();
        steady.run();
        dropLink();
        reader.forget();
        right = null;
        access = why;
        for (var wish : List.copyOf(wishes)) wish.end(RouterAction.Step.UNSURE);
        goesOn = on && watched;
        if (goesOn) comeBack();
        observer.changed();
    }

    private void dropLink() {
        if (link == null) return;
        var old = link;
        link = null;
        events = null;
        close(old);
    }

    private void close(RouterConnection old) {
        var end = closing = old.close();
        end.whenComplete((nothing, error) -> {
            if (closing != end) return;
            closing = null;
            // Somebody came back while the old one was ending.
            if (started && link == null && opening == null && access == Access.CONNECTING) attempt();
        });
    }

    /** The callbacks of one connection; those of an older one are ignored. */
    private final class Now implements RouterLink.Events {
        @Override public void changed() { if (events == this) observer.changed(); }

        /** A message did not fit: begin again at once, but at most once in 5 seconds. */
        @Override public void again() { beginAgainAfter(TimeUnit.NANOSECONDS.toMillis(lastBegun + nanos(AGAIN_MS) - now()) + 1); }

        /** The engine wants it. It may have a reason of its own, so the pauses grow: 1, 2, 4 up to 30 seconds. */
        @Override public void watchEnded(String code) { beginAgainAfter(Math.min(1000L << Math.min(ends++, 5), LONGEST_AGAIN_MS)); }

        private void beginAgainAfter(long millis) {
            if (events != this || link == null) return;
            access = Access.WAITING;
            pause.run();
            if (millis <= 0) begin(); else pause = later(millis, () -> { if (link != null) begin(); });
            observer.changed();
        }

        @Override public void lost(boolean malformed) {
            if (events != this) return;
            boolean wasLive = access == Access.LIVE;
            link = null;
            events = null;
            if (malformed) cannotRead(wasLive); else waitAndComeBack();
        }
    }

    private long now() { return around.nanos().getAsLong(); }
    private static long nanos(long millis) { return TimeUnit.MILLISECONDS.toNanos(millis); }
    private Runnable later(long millis, Runnable work) { return around.later().call(millis, work); }
}
