package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Player.NotConnected;
import app.cassist.android.Player.Outcome;
import app.cassist.android.Player.Refusal;
import app.cassist.android.Player.Reply;
import app.cassist.android.Player.RequestFailed;
import app.cassist.android.Player.Snapshot;
import app.cassist.android.PlayerView.Access;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import org.junit.After;

/** A fake player and a clock that only the test moves. All values are made up. */
class PlayerFixture {
    static final long NANOS = 1_000_000L;

    static final class Timer {
        final long at;
        final Runnable work;
        Timer(long at, Runnable work) { this.at = at; this.work = work; }
    }

    static final class Opening {
        final Player.Events events;
        final CompletableFuture<Player.Link> result = new CompletableFuture<>();
        boolean cancelled;
        Opening(Player.Events events) { this.events = events; }
    }

    /** Checks the limits of the interface, and leaves every answer to the test. */
    final class FakeLink implements Player.Link {
        final String instance;
        final Player.Events events;
        final List<CompletableFuture<Snapshot>> watches = new ArrayList<>();
        final List<Player.Command> commands = new ArrayList<>();
        final List<CompletableFuture<Reply>> replies = new ArrayList<>();
        final List<String> browsed = new ArrayList<>();
        final List<CompletableFuture<Player.Page>> pages = new ArrayList<>();
        final CompletableFuture<Void> closed = new CompletableFuture<>();
        boolean closing;

        FakeLink(String instance, Player.Events events) { this.instance = instance; this.events = events; }

        @Override public String instance() { return instance; }

        @Override public CompletableFuture<Snapshot> watch() {
            var answer = ask(watches, 1);
            if (watchAtOnce != null) answer.complete(watchAtOnce);
            return answer;
        }

        @Override public CompletableFuture<Reply> command(Player.Command command) {
            for (int i = 0; i < replies.size(); i++)
                must("one place each", replies.get(i).isDone()
                        || (commands.get(i).kind() == Player.Kind.STOP) != (command.kind() == Player.Kind.STOP));
            commands.add(command);
            var answer = ask(replies, 2);
            if (replyAtOnce != null) answer.complete(replyAtOnce);
            return answer;
        }

        @Override public CompletableFuture<Player.Page> browse(String id, String cursor) {
            browsed.add(id + "/" + cursor);
            var answer = ask(pages, 1);
            if (browseAtOnce != null) answer.completeExceptionally(browseAtOnce);
            return answer;
        }

        private <T> CompletableFuture<T> ask(List<CompletableFuture<T>> all, int limit) {
            must("not after close()", !closing);
            all.add(new CompletableFuture<>());
            must("one at a time", all.stream().filter(one -> !one.isDone()).count() <= limit);
            return all.get(all.size() - 1);
        }

        @Override public CompletableFuture<Void> close() {
            if (!closing) {
                closing = true;
                endRequests();
                if (closeAtOnce) closed.complete(null);
            }
            return closed;
        }

        void lose() { lose(false); }

        void lose(boolean malformed) {
            events.lost(malformed);
            endRequests();
        }

        private void endRequests() {
            for (var one : List.copyOf(watches)) one.completeExceptionally(new RequestFailed("lost", 0));
            for (var one : List.copyOf(pages)) one.completeExceptionally(new RequestFailed("lost", 0));
            for (var one : List.copyOf(replies)) one.complete(new Reply(Outcome.UNKNOWN, null));
        }
    }

    long now = 1_000_000 * NANOS;
    long wall = 1_800_000_000_000L;
    double chance;
    /** The opener throws this. */
    RuntimeException openerThrows;
    boolean closeAtOnce = true;
    boolean cancelAtOnce = true;
    /** The link then answers before it returns. */
    Reply replyAtOnce;
    Snapshot watchAtOnce;
    RequestFailed browseAtOnce;
    int wasLive;
    final List<Timer> timers = new ArrayList<>();
    final List<Opening> openings = new ArrayList<>();
    final List<PlayerView> views = new ArrayList<>();
    PlayerRuntime player;
    FakeLink link;

    // An exception inside a future would be lost, so collect these.
    private final List<String> broken = new ArrayList<>();

    private void must(String rule, boolean kept) { if (!kept) broken.add(rule); }

    @After public void theRulesOfTheLinkWereKept() { assertEquals(List.of(), broken); }

    PlayerRuntime.Around around() {
        return new PlayerRuntime.Around(() -> now, () -> wall, () -> chance, (delay, work) -> {
            var timer = new Timer(now + delay * NANOS, work);
            timers.add(timer);
            return () -> timers.remove(timer);
        });
    }

    Player.Opener opener() {
        return events -> {
            must("one attempt at a time", openings.stream().allMatch(one -> one.result.isDone()));
            must("the old connection is closed", link == null || link.closed.isDone());
            var opening = new Opening(events);
            openings.add(opening);
            if (openerThrows != null) {
                opening.result.cancel(false);
                throw openerThrows;
            }
            return new Player.Opening(opening.result, () -> {
                must("only an open attempt is cancelled", !opening.result.isDone());
                opening.cancelled = true;
                if (cancelAtOnce) opening.result.completeExceptionally(new NotConnected(Refusal.UNAVAILABLE, 0));
            });
        };
    }

    PlayerRuntime create(boolean live) {
        if (player != null) {
            player.stop();
            nothingLeft();
        }
        player = new PlayerRuntime(opener(), around(), () -> wasLive++, wall + 86_400_000L, live);
        player.observe(views::add);
        return player;
    }

    void advance(long millis) {
        long end = now + millis * NANOS;
        while (true) {
            var next = timers.stream().filter(timer -> timer.at <= end).min(Comparator.comparingLong(timer -> timer.at));
            if (next.isEmpty()) break;
            timers.remove(next.get());
            wall += (next.get().at - now) / NANOS;
            now = next.get().at;
            next.get().work.run();
        }
        wall += (end - now) / NANOS;
        now = end;
    }

    Opening opening() { return openings.get(openings.size() - 1); }

    /** The open attempt gets a connection. */
    FakeLink connect(String instance) {
        link = new FakeLink(instance, opening().events);
        opening().result.complete(link);
        return link;
    }

    void refuse(Refusal refusal, long retryAfter) {
        opening().result.completeExceptionally(new NotConnected(refusal, retryAfter));
    }

    Snapshot snapshot(boolean control) {
        return new Snapshot(Player.State.PLAYING, control, new Player.Track(7, "Private title", 1000, 0, null),
                null, null, null, now);
    }

    /** The open watch request gets its first snapshot. */
    void watch() { link.watches.get(link.watches.size() - 1).complete(snapshot(true)); }

    void goLive() {
        connect("one");
        watch();
        access(Access.LIVE);
    }

    void live() {
        create(true).start();
        goLive();
    }

    void access(Access expected) { assertEquals(expected, view().access()); }

    PlayerView view() {
        assertEquals("the observer knows all", views.get(views.size() - 1), player.view());
        return player.view();
    }

    /** The one timer that is set, in milliseconds from now. */
    long delay() {
        assertEquals(1, timers.size());
        return (timers.get(0).at - now) / NANOS;
    }

    CompletableFuture<CommandResult> send(Player.Kind kind) { return player.command(Player.Command.of(kind)); }

    void reply(Outcome outcome, String code) {
        link.replies.get(link.replies.size() - 1).complete(new Reply(outcome, code));
    }

    /** A command whose outcome nobody knows. The new watch has no answer yet. */
    void unknown() {
        var result = send(Player.Kind.NEXT);
        reply(Outcome.UNKNOWN, null);
        is(CommandResult.COMMAND_UNCONFIRMED, result);
    }

    static <T> void is(T expected, CompletableFuture<T> result) {
        assertTrue("it has a result", result.isDone());
        assertEquals(expected, result.getNow(null));
    }

    /** What must hold after stop(), and after access has ended. */
    void nothingLeft() {
        assertTrue(timers.isEmpty());
        assertTrue(link == null || link.closing);
    }

    void noPrivateState() {
        assertNull(view().snapshot());
        assertNull(view().folder());
    }
}
