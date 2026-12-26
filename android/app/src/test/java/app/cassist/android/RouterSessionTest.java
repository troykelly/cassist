package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Player.NotConnected;
import app.cassist.android.Player.Refusal;
import app.cassist.android.RouterAction.Step;
import app.cassist.android.RouterLink.Outcome;
import app.cassist.android.RouterLink.Reply;
import app.cassist.android.RouterSession.Access;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import org.junit.Test;

/** The rules above the connection, with a made-up engine and a clock that only the test moves. */
public final class RouterSessionTest {
    private static final Map<String, Object> NEXT = Map.of("action", "next", "input", "i1");

    private record Asked(String operation, Map<String, Object> body, CompletableFuture<Reply> reply) { }
    private record Timer(long at, Runnable work) { }

    private final class Fake implements RouterConnection {
        final String instance;
        final RouterLink.Events events;
        final List<CompletableFuture<Reply>> watches = new ArrayList<>();
        final List<Asked> asked = new ArrayList<>();
        final CompletableFuture<Void> closed = new CompletableFuture<>();
        boolean closing;
        Fake(String instance, RouterLink.Events events) { this.instance = instance; this.events = events; }
        @Override public String instance() { return instance; }
        @Override public CompletableFuture<Reply> watch() { watches.add(new CompletableFuture<>()); return watches.get(watches.size() - 1); }
        @Override public CompletableFuture<Reply> ask(String operation, Map<String, Object> body) {
            assertFalse(closing);
            asked.add(new Asked(operation, body, new CompletableFuture<>()));
            return last().reply();
        }
        @Override public CompletableFuture<Void> close() { closing = true; if (closesAtOnce) closed.complete(null); return closed; }
        Asked last() { return asked.get(asked.size() - 1); }
        /** The engine answers the watch. */
        void live() {
            try { reader.begin(WatchJson.parse("{\"engineInstance\":\"" + instance + "\",\"sequence\":0,\"at\":\"1\"}")); } catch (IOException never) { throw new AssertionError(never); }
            watches.get(watches.size() - 1).complete(new Reply(Outcome.DONE, Map.of("right", "control"), null));
        }
        void lose(boolean malformed) {
            events.lost(malformed);
            for (var one : List.copyOf(asked)) one.reply().complete(new Reply(Outcome.UNKNOWN, null, null));
            for (var one : List.copyOf(watches)) one.complete(new Reply(Outcome.UNKNOWN, null, null));
        }
    }

    private long now = -7_000_000_000L;
    private boolean closesAtOnce = true;
    private final List<Timer> timers = new ArrayList<>();
    private final List<CompletableFuture<RouterConnection>> openings = new ArrayList<>();
    private final List<String> told = new ArrayList<>();
    private RouterLink.Events events;
    private RouterReader reader;
    private int cancelled, rests;
    private long stored;
    private Fake link;
    private RouterSession session;

    private RouterSession session(boolean wasLive) { return session(wasLive, 0); }

    private RouterSession session(boolean wasLive, long refused) {
        var around = new PlayerRuntime.Around(() -> now, () -> 1_800_000_000_000L + now / 1_000_000, () -> 0, (delay, work) -> {
            var timer = new Timer(now + delay * 1_000_000, work);
            timers.add(timer);
            return () -> timers.remove(timer);
        });
        session = new RouterSession(new RouterConnection.Connector() {
            @Override public void rest() { rests++; }
            @Override public RouterLink.Opening open(RouterReader known, RouterLink.Events callbacks) {
                assertTrue("one attempt at a time", openings.stream().allMatch(CompletableFuture::isDone));
                reader = known;
                events = callbacks;
                openings.add(new CompletableFuture<>());
                return new RouterLink.Opening(openings.get(openings.size() - 1), () -> cancelled++);
            }
        }, around, new RouterSession.Observer() {
            @Override public void changed() { }
            @Override public void wasLive() { told.add("live"); }
            @Override public void refused(long since) { told.add(since == 0 ? "known again" : "refused"); stored = since; }
        }, wasLive, refused);
        session.start();
        return session;
    }

    private Fake connect(String instance) {
        link = new Fake(instance, events);
        openings.get(openings.size() - 1).complete(link);
        return link;
    }

    @org.junit.Before public void on() { RouterSession.afterRefusal = true; }
    @org.junit.After public void off() { RouterSession.afterRefusal = false; }

    @Test public void untilTheEngineIsProvenARefusedPhoneTriesNothing() {
        off();
        live();
        link.lose(false);
        advance(2000);
        refuse(Refusal.UNAUTHORIZED, 0);
        assertEquals(Access.UNKNOWN_PHONE, session.access());
        assertFalse("nothing is stored for a time that has not come", told.contains("refused"));
        int before = openings.size();
        advance(DAY);
        session.stop();
        session.start();
        assertEquals(before, openings.size());
        assertTrue(timers.isEmpty());
        session.retry();
        assertEquals("a person", before + 1, openings.size());
        openings.clear();
        timers.clear();
        session(true, 1_799_999_000L);
        assertEquals("as before: the first try of a new start", Access.CONNECTING, session.access());
        assertEquals(1, openings.size());
    }

    @Test public void theClockOfThisPhoneWasTheWrongOne() {
        long year = 365 * DAY / 1000;
        session(true, 1_800_000_000L + year);
        refuse(Refusal.UNAUTHORIZED, 0);
        assertTrue("now, not in a year", Math.abs(stored - 1_800_000_000L) < 60);
        int hours = 0;
        for (int before = openings.size(); hours < 1000; hours++, before = openings.size()) {
            advance(HOUR);
            if (openings.size() == before) break;
            refuse(Refusal.UNAUTHORIZED, 0);
        }
        assertEquals(14 * 24, hours);
    }

    @Test public void aLongerWaitThatWasAskedForCountsMore() {
        refused();
        advance(HOUR);
        refuse(Refusal.UNAVAILABLE, 3 * HOUR);
        int before = openings.size();
        advance(3 * HOUR - 1);
        assertEquals(before, openings.size());
        advance(1);
        assertEquals(before + 1, openings.size());
    }

    private static final long HOUR = 3_600_000, DAY = 24 * HOUR;

    private void refused() {
        live();
        link.lose(false);
        advance(2000);
        refuse(Refusal.UNAUTHORIZED, 0);
        assertEquals(Access.UNKNOWN_PHONE, session.access());
        assertEquals("refused", told.get(told.size() - 1));
    }

    @Test public void aRefusalCanBeUntrueForANight() {
        refused();
        long since = stored;
        for (var answer : new Refusal[]{Refusal.UNAVAILABLE, Refusal.NOT_CONFIRMED, Refusal.UNAUTHORIZED}) {
            int before = openings.size();
            advance(HOUR);
            assertEquals(before + 1, openings.size());
            refuse(answer, 0);
            assertEquals("nothing but success changes the text", Access.UNKNOWN_PHONE, session.access());
        }
        assertEquals("the first one counts", since, stored);
        advance(HOUR);
        connect("engine-2").live();
        assertEquals(Access.LIVE, session.access());
        assertEquals("known again", told.get(told.size() - 1));
        link.lose(false);
        assertEquals(Access.WAITING, session.access());
    }

    @Test public void afterTwoWeeksOnlyWhenTheAppIsOpened() {
        refused();
        int hours = 0;
        for (int before = openings.size(); hours < 1000; hours++, before = openings.size()) {
            advance(HOUR);
            if (openings.size() == before) break;
            refuse(Refusal.UNAUTHORIZED, 0);
        }
        assertEquals(14 * 24, hours);
        assertTrue(timers.isEmpty());
        session.stop();
        session.start();
        connect("engine-1").live();
        assertEquals(Access.LIVE, session.access());
    }

    @Test public void whoOpensTheAppOftenDoesNotTryOften() {
        refused();
        int before = openings.size();
        for (int n = 0; n < 12; n++) {
            session.stop();
            assertTrue("nothing runs in the pocket", timers.isEmpty());
            session.start();
            session.retry();
            if (openings.size() > before && !openings.get(openings.size() - 1).isDone()) refuse(Refusal.UNAUTHORIZED, 0);
            advance(10_000);
        }
        assertEquals("two minutes", before + 1, openings.size());
        assertEquals(Access.UNKNOWN_PHONE, session.access());
    }

    @Test public void theRefusalIsKnownAfterTheAppWasEnded() {
        session(true, 1_800_000_000L - DAY / 1000);
        assertEquals("said at once, and not after another try", Access.UNKNOWN_PHONE, session.access());
        assertEquals("opened by a person", 1, openings.size());
        refuse(Refusal.UNAUTHORIZED, 0);
        assertTrue("the time of the first one stays", told.isEmpty());
        advance(HOUR);
        assertEquals(2, openings.size());
    }

    @Test public void aPairingThatNeverWorkedDoesNotLookOn() {
        session(false);
        openings.get(0).completeExceptionally(new NotConnected(Refusal.UNAUTHORIZED, 0, true, null));
        assertEquals(Access.UNKNOWN_PHONE, session.access());
        assertTrue(timers.isEmpty());
    }

    /** Following: the person hears that the pairing has ended there, and the app looks on. */
    @Test public void itLooksOnAfterItHasSaidWhy() {
        live();
        link.lose(false);
        advance(2000);
        openings.get(openings.size() - 1).completeExceptionally(new NotConnected(Refusal.UNAUTHORIZED, 0, true, null));
        assertEquals(Access.UNKNOWN_PHONE, session.access());
        int before = openings.size();
        advance(4000);
        assertEquals(before + 1, openings.size());
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals("what was said stays", Access.UNKNOWN_PHONE, session.access());
        int listened = rests;
        session.stop();
        assertEquals("nobody listens in the pocket", listened + 1, rests);
        assertTrue(timers.isEmpty());
        session.start();
        connect("engine-1").live();
        assertEquals(Access.LIVE, session.access());
        advance(60_000); // Then the pauses begin anew.
        link.lose(false);
        before = openings.size();
        advance(2000);
        assertEquals(before + 1, openings.size());
        refuse(Refusal.UNAUTHORIZED, 0);
        before = openings.size();
        advance(3_599_999);
        assertEquals("and without that only after an hour", before, openings.size());
        advance(1);
        assertEquals(before + 1, openings.size());
    }

    private void refuse(Refusal why, long wait) { openings.get(openings.size() - 1).completeExceptionally(new NotConnected(why, wait)); }

    private void live() {
        session(false);
        connect("engine-1").live();
        assertEquals(Access.LIVE, session.access());
    }

    private void advance(long millis) {
        long end = now + millis * 1_000_000;
        while (true) {
            var next = timers.stream().filter(one -> one.at() <= end).min((a, b) -> Long.compare(a.at(), b.at()));
            if (next.isEmpty()) break;
            timers.remove(next.get());
            now = Math.max(now, next.get().at());
            next.get().work().run();
        }
        now = end;
    }

    @Test public void onlyAPairingThatHasWorkedComesBackByItself() {
        session(false);
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals(Access.NO_ANSWER, session.access());
        assertTrue(timers.isEmpty());
        session.retry();
        connect("engine-1").live();
        assertEquals(List.of("live"), told);
        assertEquals("control", session.right());
        link.lose(false);
        assertEquals(Access.WAITING, session.access());
        for (int seconds : new int[]{2, 4, 8, 16, 32, 60, 60}) { // The pauses of the contract.
            int before = openings.size();
            advance(seconds * 1000 - 1);
            assertEquals(before, openings.size());
            advance(1);
            assertEquals(before + 1, openings.size());
            refuse(Refusal.UNAVAILABLE, 0);
        }
    }

    @Test public void thePausesBeginAnewOnlyAfterAMinute() {
        live();
        link.lose(false);
        advance(2000);
        connect("engine-1").live();
        advance(59_000);
        link.lose(false);
        advance(2000);
        assertEquals(2, openings.size());
        advance(2000);
        connect("engine-1").live();
        advance(60_000);
        link.lose(false);
        advance(2000);
        assertEquals(4, openings.size());
    }

    @Test public void theEngineCanAskForTimeAndNobodySkipsIt() {
        live();
        link.lose(false);
        advance(2000);
        refuse(Refusal.UNAVAILABLE, 100_000);
        session.retry();
        advance(50_000);
        session.stop();
        session.start();
        session.retry();
        advance(49_999);
        assertEquals(2, openings.size());
        advance(2);
        assertEquals(3, openings.size());
    }

    @Test public void thatTimeIsForgottenOnceItIsLiveAgain() {
        live();
        link.lose(false);
        advance(2000);
        refuse(Refusal.UNAVAILABLE, 10_000);
        advance(10_000);
        connect("engine-1").live();
        now -= 9_500_000_000L; // As if the engine had asked for more than has passed.
        link.lose(false);
        advance(8000); // The third pause, without the wish of the engine.
        assertEquals(4, openings.size());
    }

    @Test public void noAccessForNowIsNoLostConnection() {
        live();
        assertNull(session.noAccess());
        link.lose(false);
        advance(2000);
        openings.get(openings.size() - 1).completeExceptionally(new NotConnected(Refusal.UNAVAILABLE, 60_000, false, "limit_unknown"));
        assertEquals("the pairing stays", Access.WAITING, session.access());
        assertEquals("limit_unknown", session.noAccess());
        int before = openings.size();
        advance(59_999);
        assertEquals(before, openings.size());
        advance(1);
        refuse(Refusal.UNAVAILABLE, 0);
        assertNull("now nobody answers", session.noAccess());
        advance(HOUR);
        openings.get(openings.size() - 1).completeExceptionally(new NotConnected(Refusal.UNAVAILABLE, 60_000, false, "a word of tomorrow"));
        assertEquals("a word of tomorrow", session.noAccess());
        advance(60_000);
        connect("engine-1").live();
        assertNull(session.noAccess());
    }

    @Test public void onlyTheseEndIt() {
        off();
        Object[][] cases = {{Refusal.UNAUTHORIZED, Access.UNKNOWN_PHONE}, {Refusal.NOT_CONFIRMED, Access.NOT_CONFIRMED}, {Refusal.UPDATE_NEEDED, Access.UPDATE_NEEDED}};
        for (Object[] one : cases) {
            openings.clear();
            timers.clear();
            live();
            link.lose(false);
            advance(2000);
            refuse((Refusal) one[0], 0);
            assertEquals(one[1], session.access());
            assertNull(session.right());
            assertNull(session.seen().at());
            assertTrue(timers.isEmpty());
            session.stop();
            session.start();
            assertEquals(2, openings.size());
            session.retry();
            assertEquals("a person may always try", 3, openings.size());
            session.stop();
        }
        openings.clear();
        live();
        link.lose(false);
        advance(2000);
        connect("engine-1").watches.get(0).complete(new Reply(Outcome.REFUSED, null, new RouterWire.Refusal("forbidden", -1, null, null, 0)));
        assertEquals(Access.UNKNOWN_PHONE, session.access());
    }

    @Test public void aWishThatWasLostIsSentAgainOnce() {
        live();
        var ended = session.act("transport", NEXT);
        var first = link.last().body();
        link.lose(false);
        assertFalse(ended.isDone());
        advance(2000);
        connect("engine-1").live();
        assertEquals("the same id and content", first, link.last().body());
        link.last().reply().complete(new Reply(Outcome.DONE, Map.of("repeated", true), null));
        assertEquals(Step.DONE, ended.getNow(null).step());
        advance(120_000);
        assertEquals(1, link.asked.size());
    }

    @Test public void laterTheAppOnlyAsks() {
        live();
        var ended = session.act("transport", NEXT);
        link.lose(false);
        advance(2000);
        refuse(Refusal.UNAVAILABLE, 0);
        advance(4000);
        refuse(Refusal.UNAVAILABLE, 0);
        advance(8000);
        connect("engine-1").live();
        assertEquals(true, link.last().body().get("ask"));
        link.last().reply().complete(new Reply(Outcome.REFUSED, null, new RouterWire.Refusal("not_received", -1, null, null, 0)));
        assertEquals(Step.NOT_DONE, ended.getNow(null).step());
    }

    @Test public void afterARestartOrWithoutAConnectionTheWishEndsUnsure() {
        live();
        var ended = session.act("transport", NEXT);
        link.lose(false);
        advance(2000);
        connect("engine-2").live();
        assertEquals(Step.UNSURE, ended.getNow(null).step());
        assertTrue(link.asked.isEmpty());
        ended = session.act("transport", NEXT);
        link.lose(false);
        for (int i = 0; i < 20; i++) { advance(60_000); if (!openings.get(openings.size() - 1).isDone()) refuse(Refusal.UNAVAILABLE, 0); }
        assertEquals(Step.UNSURE, ended.getNow(null).step());
        assertEquals("nothing is sent without a connection", Step.NOT_DONE, session.act("transport", NEXT).getNow(null).step());
    }

    @Test public void aRefusalKeepsItsReason() {
        live();
        var ended = session.act("transport", NEXT);
        link.last().reply().complete(new Reply(Outcome.REFUSED, null, new RouterWire.Refusal("output_in_use", -1, null, "o1", 0)));
        assertEquals("output_in_use", ended.getNow(null).refusal().code());
        assertEquals("Ended REFUSED", ended.getNow(null).toString());
    }

    @Test public void aWatchThatDoesNotFitBeginsAgainButNotAllTheTime() {
        live();
        events.again();
        assertEquals(Access.WAITING, session.access());
        assertEquals("what is shown is old", Step.NOT_DONE, session.act("transport", NEXT).getNow(null).step());
        assertTrue(link.asked.isEmpty());
        assertEquals(1, link.watches.size());
        advance(5001);
        assertEquals(2, link.watches.size());
        link.live();
        advance(6000);
        events.again();
        assertEquals("the last one is long ago", 3, link.watches.size());
        link.live();
        for (int seconds : new int[]{1, 2, 4, 8, 16, 30, 30}) { // The engine ends it again and again.
            int before = link.watches.size();
            events.watchEnded("resync_required");
            advance(seconds * 1000 - 1);
            assertEquals(before, link.watches.size());
            advance(1);
            assertEquals(before + 1, link.watches.size());
            link.live();
        }
        assertEquals(Access.LIVE, session.access());
        assertEquals(1, openings.size());
    }

    @Test public void leavingStopsEverything() {
        closesAtOnce = false;
        live();
        var ended = session.act("transport", NEXT);
        session.stop();
        assertTrue(link.closing);
        assertEquals(Step.UNSURE, ended.getNow(null).step());
        assertTrue(timers.isEmpty());
        session.start();
        assertEquals("a phone has one connection", 1, openings.size());
        link.closed.complete(null);
        assertEquals(2, openings.size());
        session.stop();
        assertEquals(1, cancelled);
        var late = connect("engine-1"); // It came through all the same.
        assertTrue(late.closing);
        assertTrue(late.watches.isEmpty());
        advance(600_000);
        assertEquals(2, openings.size());
    }

    @Test public void aBrokenEngineIsNotShown() {
        live();
        link.lose(true);
        assertNull(session.seen().at());
        assertEquals("once can be a mishap", Access.WAITING, session.access());
        advance(2000);
        connect("engine-1").lose(true);
        assertEquals(Access.UPDATE_NEEDED, session.access());
        assertNull(session.seen().at());
    }

    /** "Malformed messages" in api/app-wire/local-player.md. */
    @Test public void aSecondBrokenMessageWaitsForAnUpdate() {
        live();
        link.lose(true);
        advance(2000);
        connect("engine-1").live();
        advance(59_000);
        link.lose(true);
        assertEquals("also while it was live", Access.UPDATE_NEEDED, session.access());
        int before = openings.size();
        advance(300_000);
        session.stop();
        assertTrue(timers.isEmpty());
        session.start(); // Looking again does not shorten it.
        advance(599_999);
        assertEquals(before, openings.size());
        advance(2);
        assertEquals(before + 1, openings.size());
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals("no engine there: the usual pauses", Access.WAITING, session.access());
        advance(4000);
        assertEquals(before + 2, openings.size());
    }

    @Test public void aMinuteOfPeaceForgetsABrokenMessage() {
        live();
        link.lose(true);
        advance(2000);
        connect("engine-1").live();
        advance(60_000);
        link.lose(true);
        assertEquals(Access.WAITING, session.access());
    }

    @Test public void aPersonNeedNotWaitForTheUpdate() {
        live();
        link.lose(false);
        advance(2000);
        connect("engine-1").watches.get(0).complete(new Reply(Outcome.REFUSED, null, new RouterWire.Refusal("invalid_request", -1, null, null, 0)));
        assertEquals(Access.UPDATE_NEEDED, session.access());
        session.retry();
        assertEquals(3, openings.size());
        connect("engine-1").live();
        advance(3_600_000);
        assertEquals("the planned attempt is gone", 3, openings.size());
        assertEquals(Access.LIVE, session.access());
    }

    @Test public void onlyAPairingThatHasWorkedWaitsForAnUpdate() {
        session(false);
        connect("engine-1").lose(true);
        assertEquals(Access.UPDATE_NEEDED, session.access());
        assertTrue(timers.isEmpty());
    }

    @Test public void aSliderSendsOnlyTheNewest() {
        live();
        session.slide("output", Map.of("id", "o1", "percent", 41));
        assertEquals(Map.of("id", "o1", "percent", 41), link.last().body());
        link.lose(false);
        session.slide("output", Map.of("id", "o1", "percent", 42));
        advance(2000);
        connect("engine-1").live();
        assertTrue(link.asked.isEmpty());
    }
}
