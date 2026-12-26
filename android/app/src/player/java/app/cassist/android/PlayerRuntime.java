package app.cassist.android;

import app.cassist.android.Player.Outcome;
import app.cassist.android.PlayerView.Access;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Objects;
import java.util.Queue;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.function.DoubleSupplier;
import java.util.function.LongSupplier;

/**
 * One paired player: its connection, commands and folders, by the rules of
 * api/app-wire/local-player.md. android/player-rules.md says what the user sees.
 *
 * <p>Everything here runs on one lane, also the calls of the screen. Nothing polls. Each timer
 * runs once: the next attempt, the live minute and the quiet minute.
 */
final class PlayerRuntime {
    /** Calls back once on the lane, unless the returned action ran first. */
    interface Later {
        Runnable call(long delayMillis, Runnable work);
    }

    /**
     * Time and chance, so that tests need neither.
     *
     * @param nanos the monotonic clock that the opener has too: it stamps the snapshots, and
     *              {@link PlayerPosition} needs its time
     * @param wallMillis the time since 1970
     * @param chance from 0 to 1
     */
    record Around(LongSupplier nanos, LongSupplier wallMillis, DoubleSupplier chance, Later later) { }

    /** What the app keeps with the pairing. Called on the lane. */
    interface Memory {
        /** A watch was live with this pairing. Called once. */
        void wasLive();
    }

    /** May call back into the player. It must not throw. */
    interface Observer {
        void changed(PlayerView view);
    }

    private static final long[] RECONNECT_MILLIS = {2_000, 4_000, 8_000, 16_000, 32_000, 60_000};
    private static final long LIVE_MILLIS = 60_000;
    // The engine closes a connection without a watch after this.
    private static final long IDLE_MILLIS = 60_000;
    // An update of the engine takes longer than any usual delay.
    private static final long UPDATE_MILLIS = 15 * 60_000;
    // A year. More could overflow the clock, and then there would be no delay at all.
    private static final long LONGEST_MILLIS = 365L * 86_400_000;
    private static final long EARLY_NANOS = 2_000_000_000L;
    private static final long REFUSED_NANOS = 60_000_000_000L;
    private static final int MAX_PAGES = 16;
    // A watch may be tried again after these. not_found ends access; every other code means "update needed".
    private static final Set<String> WATCH_RETRY_CODES = Set.of(
            "lost", "resync_required", "unavailable", "rate_limited", "deadline_exceeded", "cancelled");
    // Any other error says that the engine does not follow the contract.
    private static final Set<String> COMMAND_ERRORS = Set.of(
            "unavailable", "rate_limited", "deadline_exceeded", "cancelled", "forbidden");

    private final Player.Opener opener;
    private final Around around;
    private final Memory memory;
    private final long endsAtMillis;
    private final PlayerGuard guard;
    private final Alarm retry = new Alarm();
    private final Alarm live = new Alarm();
    private final Alarm quiet = new Alarm();

    // What the screen sees.
    private Observer observer;
    private PlayerView shown;
    private final Queue<Runnable> answers = new ArrayDeque<>();
    private boolean working;
    private boolean telling;

    // The connection.
    private boolean started;
    private Access access = Access.CONNECTING;
    private Player.Snapshot snapshot;
    private String instance;
    private Player.Link link;
    private LinkEvents events;
    private CompletableFuture<Void> closing;
    /** An attempt is under way: it waits for the old connection, opens one, or registers a watch. */
    private boolean trying;
    private Player.Opening opening;
    /** The final state from which the user asked for this attempt, or null. */
    private Access askedFrom;
    private boolean watched;
    private int failures;
    /** A message broke the contract, and no watch has been live for a minute since. */
    private boolean misread;
    /** UPDATE_NEEDED, but a later attempt is planned: the engine may be updated by then. */
    private boolean updateLater;
    private long lastDelay;
    private Long notBefore;
    /** The end of the time that the engine asked for. Nothing may try earlier, not even the user. */
    private Long engineNotBefore;
    private Long lastEarly;
    /** The last 401. Nobody asks again within a minute of it. */
    private Long lastRefused;

    // Commands.
    /** The engine said so, and no later snapshot allows control. */
    private boolean forbidden;
    private Sent stopSent;
    private Sent otherSent;

    // The open folder.
    private PlayerView.Folder folder;
    private String cursor;
    private Player.Link cursorLink;
    private int pages;
    private Run run;
    private boolean browsing;

    /**
     * Starts blocked, because nobody knows whether an earlier run of the app left a command
     * without a reply. The first snapshot, which every command waits for anyway, is enough.
     *
     * @param endsAtMillis the saved end of the pairing, since 1970
     * @param wasLive whether {@link Memory#wasLive} was ever called for this pairing
     */
    PlayerRuntime(Player.Opener opener, Around around, Memory memory, long endsAtMillis,
                  boolean wasLive) {
        this.opener = opener;
        this.around = around;
        this.memory = memory;
        this.endsAtMillis = endsAtMillis;
        watched = wasLive;
        guard = new PlayerGuard(around.nanos(), true);
    }

    // For the screen

    /** The one observer, or null. It gets the present view at once, and later each different one. */
    void observe(Observer next) {
        observer = next;
        shown = null;
        lane(() -> { });
    }

    PlayerView view() {
        boolean viewOnly = viewOnly();
        return new PlayerView(access, snapshot, folder, run != null, guard.unconfirmed(), viewOnly,
                access == Access.LIVE && !viewOnly && !guard.needsSnapshot(),
                link != null && !viewOnly, stopSent != null || otherSent != null);
    }

    private boolean viewOnly() { return forbidden || (snapshot != null && !snapshot.controlAllowed()); }

    /** The app is visible. */
    void start() {
        lane(() -> {
            if (started) return;
            started = true;
            boolean later = updateLater && access == Access.UPDATE_NEEDED;
            if (later || access == Access.CONNECTING || access == Access.WAITING) {
                long left = notBefore == null ? 0 : notBefore - now();
                if (left > 0) {
                    if (!later) access = Access.WAITING;
                    retry.set(millis(left), this::attempt);
                } else {
                    if (!later) access = Access.CONNECTING;
                    attempt();
                }
            }
        });
    }

    /** The app is hidden, or the pairing is being removed. Leaves no timer, and soon no connection. */
    void stop() {
        lane(() -> {
            if (!started) return;
            started = false;
            guard.tick();
            retry.clear();
            forgetWatch();
            trying = false;
            dropLink();
            if (askedFrom != null) access = askedFrom; // only the user may try this again
            else if (access == Access.LIVE) access = Access.CONNECTING;
            askedFrom = null;
            if (opening != null) { // the next one waits until this has ended
                events = null;
                opening.cancel().run();
            }
        });
    }

    /**
     * "Try again". Does nothing if there is nothing to try, or if it comes too soon. While waiting
     * it skips our own delay, but not the time that the engine asked for.
     */
    void retry() {
        lane(() -> {
            if (!started || trying) return;
            switch (access) {
                case NO_ANSWER, NOT_CONFIRMED, UPDATE_NEEDED -> askedFrom = access;
                case REMOVED -> {
                    // It can come from a wrong clock there, and then the same pairing works again: "After a 401" in local-player.md.
                    if (lastRefused != null && now() - lastRefused < REFUSED_NANOS) return;
                    askedFrom = access;
                }
                case WAITING -> {
                    if (lastEarly != null && now() - lastEarly < EARLY_NANOS) return;
                    lastEarly = now();
                }
                default -> { return; }
            }
            if (engineNotBefore != null && engineNotBefore - now() > 0) {
                // Then it is made as soon as that time is over. After stop() and start() too, but
                // from a final state only if the user asks again.
                waitForEngine();
                return;
            }
            access = Access.CONNECTING;
            attempt();
        });
    }

    /** Sends a command at most once. The result always comes, and never as an exception. */
    CompletableFuture<CommandResult> command(Player.Command command) {
        var promise = new CompletableFuture<CommandResult>();
        lane(() -> {
            boolean stop = command.kind() == Player.Kind.STOP;
            if (viewOnly()) {
                answer(promise, CommandResult.VIEW_ONLY);
                return;
            }
            // Stop needs a connection, but no watch.
            if (link == null || !(access == Access.LIVE || stop)) {
                answer(promise, CommandResult.PLAYER_CLOSED);
                return;
            }
            quietOver();
            if (!guard.allows(command.kind())) {
                answer(promise, CommandResult.STILL_CHECKING);
            } else if (stop && stopSent != null) {
                // Nothing can have been sent after an open Stop, so its reply serves this one too.
                stopSent.promises.add(promise);
            } else if (!stop && (stopSent != null || otherSent != null)) {
                answer(promise, CommandResult.COMMAND_BUSY); // as the engine would say
            } else {
                send(command, stop, promise);
            }
        });
        return promise;
    }

    /** Opens a folder, or the library root for null. The old folder stays until its first page is here. */
    CompletableFuture<BrowseResult> openFolder(String id) {
        var promise = new CompletableFuture<BrowseResult>();
        lane(() -> {
            endRun(BrowseResult.REPLACED);
            if (access != Access.LIVE) {
                answer(promise, BrowseResult.BROWSE_CLOSED);
                return;
            }
            // The engine forgets the old list as soon as it admits the new request.
            forgetCursor();
            run = new Run(id, null, promise);
            fetch();
        });
        return promise;
    }

    /** Loads the next page of the open folder. While a page is loading, this waits for that one. */
    CompletableFuture<BrowseResult> moreOfFolder() {
        var promise = new CompletableFuture<BrowseResult>();
        lane(() -> {
            if (run != null) {
                run.promises.add(promise);
            } else if (access != Access.LIVE || folder == null) {
                answer(promise, BrowseResult.BROWSE_CLOSED);
            } else if (!folder.more()) {
                answer(promise, BrowseResult.LOADED);
            } else if (cursor == null || cursorLink != link) {
                forgetFolder();
                answer(promise, BrowseResult.BROWSE_EXPIRED);
            } else {
                run = new Run(folder.id(), cursor, promise);
                fetch();
            }
        });
        return promise;
    }

    // Connection

    private void attempt() {
        trying = true;
        retry.clear();
        live.clear();
        // If stop() cuts this attempt off, start() must not get around the delay.
        notBefore = lastDelay == 0 ? null : now() + lastDelay * 1_000_000;
        if (link != null) register();
        else if (closing == null && opening == null) open(); // otherwise the end of the old one goes on: a controller has one connection
    }

    private void open() {
        var mine = events = new LinkEvents();
        Player.Opening attempt;
        try {
            attempt = opener.open(mine);
        } catch (RuntimeException broken) { // a failed attempt like any other
            failed(broken);
            return;
        }
        opening = attempt;
        attempt.link().whenComplete((opened, error) -> lane(() -> {
            opening = null;
            if (events != mine) cut(opened, error);
            else if (error != null) failed(error);
            else opened(opened, mine);
        }));
    }

    /** An attempt that stop() ended is over. It is no failure, but the engine can have asked for time. */
    private void cut(Player.Link opened, Throwable error) {
        if (error == null) {
            close(opened);
            return;
        }
        if (cause(error) instanceof Player.NotConnected last && last.refusal != Player.Refusal.UNAVAILABLE) {
            failed(error); // A final answer stays one, whoever still waits for it.
            return;
        }
        if (cause(error) instanceof Player.NotConnected refused && refused.retryAfterMs > 0) {
            askedToWait(refused.retryAfterMs);
            boolean later = notBefore == null || engineNotBefore - notBefore > 0;
            if (trying || started && later && (access == Access.WAITING || updateLater && access == Access.UPDATE_NEEDED)) {
                trying = false;
                waitForEngine();
            } else if (later) {
                notBefore = engineNotBefore;
            }
        } else if (trying) {
            open();
        }
    }

    /** Plans the attempt that the user or start() wants, without a random part. */
    private void waitForEngine() {
        access = Access.WAITING;
        lastEarly = notBefore = engineNotBefore;
        retry.set(millis(notBefore - now()), this::attempt);
    }

    private static Throwable cause(Throwable failure) {
        return failure instanceof CompletionException && failure.getCause() != null ? failure.getCause() : failure;
    }

    private void opened(Player.Link opened, LinkEvents mine) {
        link = opened;
        if (askedFrom == Access.NOT_CONFIRMED) askedFrom = null; // it has proven itself now
        if (instance != null && !instance.equals(opened.instance())) {
            // The same player after a restart. It knows none of the old identifiers.
            forgetState();
        }
        instance = opened.instance();
        if (mine.malformed) cannotRead(false);
        else if (mine.dead) failed(new Player.RequestFailed("lost", 0));
        else register();
    }

    private void register() {
        Player.Link on = link;
        LinkEvents mine = events;
        mine.latest = null;
        mine.ended = null;
        int epoch = guard.epoch();
        on.watch().whenComplete((first, error) -> lane(() -> {
            if (link != on) return;
            if (error != null) {
                failed(error);
            } else if (mine.ended != null) {
                failed(new Player.RequestFailed(mine.ended, 0));
            } else {
                boolean newer = mine.latest != null && mine.latest.receivedNanos() - first.receivedNanos() >= 0;
                guard.snapshot(epoch);
                live(newer ? mine.latest : first);
            }
        }));
    }

    private void live(Player.Snapshot now) {
        trying = false;
        askedFrom = null;
        access = Access.LIVE;
        show(now);
        notBefore = engineNotBefore = null;
        lastDelay = 0;
        updateLater = false;
        live.set(LIVE_MILLIS, () -> {
            failures = 0;
            misread = false;
        });
        armQuiet();
        if (!watched) {
            watched = true;
            memory.wasLive();
        }
        // A command can have become unknown while the watch was being registered.
        // Then this snapshot is too old to count.
        if (guard.needsSnapshot()) attempt();
    }

    private void show(Player.Snapshot next) {
        snapshot = next;
        if (next.controlAllowed()) forbidden = false;
    }

    /** Decide between waiting and stopping for good. */
    private void failed(Throwable failure) {
        trying = false;
        Throwable error = cause(failure);
        if (error instanceof Player.RequestFailed refused) {
            if (refused.code.equals("not_found")) {
                end(Access.REMOVED);
            } else if (!WATCH_RETRY_CODES.contains(refused.code)) {
                end(Access.UPDATE_NEEDED);
            } else {
                if (refused.code.equals("lost")) dropLink();
                waitFor(refused.retryAfterMs);
            }
            return;
        }
        long retryAfter = 0;
        if (error instanceof Player.NotConnected refused) {
            switch (refused.refusal) {
                case NOT_CONFIRMED -> { end(Access.NOT_CONFIRMED); return; }
                case UPDATE_NEEDED -> { end(Access.UPDATE_NEEDED); return; }
                case UNAUTHORIZED -> {
                    // Nobody says why, and only the engine knows the end: this phone never looks at a date for it.
                    lastRefused = now();
                    end(Access.REMOVED);
                    return;
                }
                case UNAVAILABLE -> retryAfter = refused.retryAfterMs;
            }
        }
        askedToWait(retryAfter);
        dropLink();
        // A refusal for now comes after the check of the pin, so the player has proven itself.
        // Without one the doubt stays, and only the user may try again.
        if (askedFrom == Access.NOT_CONFIRMED && (retryAfter == 0 || !watched)) end(Access.NOT_CONFIRMED);
        else waitFor(retryAfter);
    }

    /** Plan the next attempt, if one is allowed. The old state stays, but is stale. */
    private void waitFor(long retryAfter) {
        askedToWait(retryAfter);
        askedFrom = null;
        updateLater = false;
        forgetWatch();
        if (!watched) {
            dropLink();
            access = Access.NO_ANSWER;
            return;
        }
        access = Access.WAITING;
        long step = RECONNECT_MILLIS[Math.min(failures, RECONNECT_MILLIS.length - 1)];
        failures++;
        // An earlier wish of the engine can still hold, if a reply to Stop broke the contract meanwhile.
        long asked = engineNotBefore == null ? 0 : millis(engineNotBefore - now());
        lastDelay = (long) (Math.max(step, asked) * (1 + around.chance().getAsDouble() * 0.5));
        notBefore = now() + lastDelay * 1_000_000;
        if (lastDelay >= IDLE_MILLIS) dropLink();
        if (started) retry.set(lastDelay, this::attempt);
    }

    /** This holds in every state, until a watch is live. */
    private void askedToWait(long retryAfter) {
        if (retryAfter <= 0) return;
        long until = now() + Math.min(retryAfter, LONGEST_MILLIS) * 1_000_000;
        if (engineNotBefore == null || until - engineNotBefore > 0) engineNotBefore = until;
    }

    /** Stop until the user acts. */
    private void end(Access why) {
        askedFrom = null;
        updateLater = false;
        lastDelay = 0;
        notBefore = null;
        retry.clear();
        forgetWatch();
        dropLink();
        forgetState();
        instance = null;
        access = why;
    }

    /** Each message could be read, but the answer does not fit the request. The usual delay is enough. */
    private void notFitting() {
        dropLink();
        forgetState();
        waitFor(0);
    }

    /**
     * The engine broke the contract: use nothing of it. Once, that can be a mishap. If it comes
     * again, or before a watch was live, the engine may be newer than this app, or older.
     */
    private void cannotRead(boolean wasLive) {
        boolean again = misread || !wasLive;
        misread = true;
        trying = false;
        dropLink();
        forgetState();
        if (!again) {
            waitFor(0);
            return;
        }
        if (!watched) {
            end(Access.UPDATE_NEEDED); // It has never worked, so only the user may try again.
            return;
        }
        askedFrom = null;
        forgetWatch();
        access = Access.UPDATE_NEEDED;
        updateLater = true;
        long asked = engineNotBefore == null ? 0 : millis(engineNotBefore - now());
        lastDelay = (long) (Math.max(UPDATE_MILLIS, asked) * (1 + around.chance().getAsDouble() * 0.5));
        notBefore = now() + lastDelay * 1_000_000;
        if (started) retry.set(lastDelay, this::attempt);
    }

    private void forgetWatch() {
        guard.lost();
        live.clear();
        quiet.clear();
    }

    private void forgetState() {
        snapshot = null;
        forbidden = false;
        forgetFolder();
    }

    /** Ends the connection and all that is open on it. */
    private void dropLink() {
        if (link == null) return;
        Player.Link old = link;
        link = null;
        events = null;
        trying = false;
        browsing = false;
        endRun(BrowseResult.BROWSE_CLOSED);
        for (Sent sent : new Sent[]{otherSent, stopSent})
            if (sent != null) replied(sent, new Player.Reply(Outcome.UNKNOWN, null));
        close(old);
    }

    private void close(Player.Link old) {
        closing = old.close();
        closing.whenComplete((nothing, error) -> lane(() -> {
            closing = null;
            if (trying && opening == null && link == null) open();
        }));
    }

    /** The callbacks of one link; those of an older link are ignored. */
    private final class LinkEvents implements Player.Events {
        // What arrived before the attempt could go on.
        private Player.Snapshot latest;
        private String ended;
        private boolean dead, malformed;

        @Override public void snapshot(Player.Snapshot next) {
            lane(() -> {
                if (events != this) return;
                if (trying) latest = next;
                else if (access == Access.LIVE) show(next);
            });
        }

        @Override public void watchEnded(String code) {
            lane(() -> {
                if (events != this) return;
                if (trying) ended = code;
                else if (access == Access.LIVE) failed(new Player.RequestFailed(code, 0));
            });
        }

        @Override public void lost(boolean malformed) {
            lane(() -> {
                if (events != this) return;
                if (opening != null) {
                    dead = true;
                    this.malformed = malformed;
                } else if (malformed && (trying || access == Access.LIVE)) cannotRead(!trying);
                else if (malformed) { // the delay goes on
                    dropLink();
                    forgetState();
                }
                else if (trying || access == Access.LIVE) failed(new Player.RequestFailed("lost", 0));
                else dropLink(); // the engine closed an idle connection; the delay goes on
            });
        }
    }

    // Commands

    private static final class Sent {
        private final Player.Link link;
        private final int epoch;
        private final List<CompletableFuture<CommandResult>> promises = new ArrayList<>();
        Sent(Player.Link link, int epoch) { this.link = link; this.epoch = epoch; }
    }

    private void send(Player.Command command, boolean stop, CompletableFuture<CommandResult> promise) {
        var sent = new Sent(link, guard.sent());
        sent.promises.add(promise);
        if (stop) stopSent = sent;
        else otherSent = sent;
        armQuiet();
        link.command(command).whenComplete((reply, error) -> lane(() ->
                replied(sent, error == null ? reply : new Player.Reply(Outcome.UNKNOWN, null))));
    }

    private void replied(Sent sent, Player.Reply reply) {
        if (sent == stopSent) stopSent = null;
        else if (sent == otherSent) otherSent = null;
        else return; // the connection ended first, so it is unknown already
        CommandResult result = CommandResult.of(reply);
        boolean unknown = result == CommandResult.COMMAND_UNCONFIRMED;
        if (unknown) guard.unknown();
        else if (result == CommandResult.ACCEPTED) guard.accepted(sent.epoch);
        else if (result == CommandResult.VIEW_ONLY) forbidden = true;
        armQuiet();
        if (link == sent.link) {
            boolean error = reply.outcome() == Outcome.ERROR;
            if (error && "not_found".equals(reply.code())) end(Access.REMOVED);
            else if (error ? !COMMAND_ERRORS.contains(String.valueOf(reply.code()))
                    : unknown && reply.outcome() == Outcome.REJECTED) notFitting();
            // Once and at once, on this connection. The old snapshot stays until then.
            else if (unknown && access == Access.LIVE && !trying) attempt();
        }
        for (var promise : sent.promises) answer(promise, result);
    }

    private void armQuiet() {
        Long due = guard.due();
        if (due == null) quiet.clear();
        else quiet.set(millis(due - now()), this::quietOver);
    }

    private void quietOver() {
        guard.tick();
        armQuiet();
    }

    // Folders

    private static final class Run {
        private final String id;
        private final String cursor;
        private final List<CompletableFuture<BrowseResult>> promises = new ArrayList<>();
        Run(String id, String cursor, CompletableFuture<BrowseResult> promise) {
            this.id = id;
            this.cursor = cursor;
            promises.add(promise);
        }
    }

    /** The link has one place for browsing. So a new run waits for the late answer of the old one. */
    private void fetch() {
        if (browsing) return;
        if (access != Access.LIVE) {
            endRun(BrowseResult.BROWSE_CLOSED);
            return;
        }
        browsing = true;
        Player.Link on = link;
        Run mine = run;
        on.browse(mine.id, mine.cursor).whenComplete((page, error) -> lane(() -> {
            if (link != on) return;
            browsing = false;
            if (run != mine) {
                if (run != null) fetch();
            } else if (error != null) {
                browseFailed(error);
            } else if (fits(page)) {
                add(page);
                endRun(BrowseResult.LOADED);
            } else {
                notFitting();
            }
        }));
    }

    private void browseFailed(Throwable failure) {
        Throwable error = cause(failure);
        BrowseResult result = BrowseResult.failed(
                error instanceof Player.RequestFailed refused ? refused.code : null);
        if (result == BrowseResult.BROWSE_EXPIRED
                || (result == BrowseResult.BROWSE_GONE && run.cursor != null)) forgetFolder();
        endRun(result);
    }

    /** All pages of one run are of one folder, end after 16, and name nothing twice. */
    private boolean fits(Player.Page page) {
        boolean first = run.cursor == null;
        if (run.id != null && !run.id.equals(page.id())) return false;
        if (page.nextCursor() != null && (page.items().isEmpty() || (first ? 1 : pages + 1) >= MAX_PAGES)) return false;
        Set<String> seen = new HashSet<>();
        seen.add(page.id());
        if (!first) {
            if (!Objects.equals(folder.title(), page.title()) || folder.truncated() != page.truncated()) return false;
            for (Player.Item item : folder.items()) seen.add(item.id());
        }
        for (Player.Item item : page.items()) if (!seen.add(item.id())) return false;
        return true;
    }

    private void add(Player.Page page) {
        boolean first = run.cursor == null;
        List<Player.Item> items = first ? new ArrayList<>() : new ArrayList<>(folder.items());
        items.addAll(page.items());
        pages = first ? 1 : pages + 1;
        cursor = page.nextCursor();
        cursorLink = link;
        folder = new PlayerView.Folder(page.id(), page.title(), items, page.truncated(), cursor != null);
    }

    private void endRun(BrowseResult result) {
        if (run == null) return;
        Run old = run;
        run = null;
        for (var promise : old.promises) answer(promise, result);
    }

    private void forgetFolder() {
        folder = null;
        forgetCursor();
    }

    private void forgetCursor() {
        cursor = null;
        cursorLink = null;
    }

    // Helpers

    /**
     * Runs one step. Only when it is complete, the observer hears of it, and then those who wait
     * for a result. So both may call back into this class.
     */
    private void lane(Runnable step) {
        if (working) {
            step.run();
            return;
        }
        working = true;
        try {
            step.run();
        } finally {
            working = false;
            tell();
        }
    }

    private void tell() {
        if (telling) return;
        telling = true;
        RuntimeException problem = null;
        try {
            while (true) {
                PlayerView now = view();
                Runnable next;
                if (observer != null && !now.equals(shown)) {
                    shown = now;
                    next = () -> observer.changed(now);
                } else if ((next = answers.poll()) == null) {
                    break;
                }
                try {
                    next.run();
                } catch (RuntimeException error) { // whoever waits must still get a result
                    if (problem == null) problem = error;
                }
            }
        } finally {
            telling = false;
        }
        if (problem != null) throw problem;
    }

    private <T> void answer(CompletableFuture<T> promise, T result) {
        answers.add(() -> promise.complete(result));
    }

    private long now() { return around.nanos().getAsLong(); }

    /** Rounded up, so that no timer runs too early. */
    private static long millis(long nanos) { return Math.max(0, (nanos + 999_999) / 1_000_000); }

    /** One timer. A call that was already on its way when it was cleared does nothing. */
    private final class Alarm {
        private Runnable cancel;
        private int turn;

        void set(long delayMillis, Runnable work) {
            clear();
            int mine = turn;
            cancel = around.later().call(delayMillis, () -> {
                if (mine != turn) return;
                cancel = null;
                turn++;
                lane(work);
            });
        }

        void clear() {
            turn++;
            if (cancel == null) return;
            cancel.run();
            cancel = null;
        }
    }
}
