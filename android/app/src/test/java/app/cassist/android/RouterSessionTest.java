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
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import org.junit.Test;

/** The rules above the connection, with a made-up engine and a clock that only the test moves. */
public final class RouterSessionTest {
    private static final Map<String, Object> NEXT = Map.of("action", "next", "input", "i1");

    private static final RouterIntent.Scope PLAYER = new RouterIntent.Scope(Set.of("i1"), Set.of());
    private static final RouterIntent.Scope ROOM = new RouterIntent.Scope(Set.of(), Set.of("o1"));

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
    private Fake link;
    private RouterSession session;

    private RouterSession session(boolean wasLive) {
        var around = new PlayerRuntime.Around(() -> now, () -> 0, () -> 0, (delay, work) -> {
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
        }, wasLive);
        session.start();
        return session;
    }

    private Fake connect(String instance) {
        link = new Fake(instance, events);
        openings.get(openings.size() - 1).complete(link);
        return link;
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
        advance(600_000);
        assertEquals("and without that it stops", before, openings.size());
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
        advance(60_000);
        openings.get(openings.size() - 1).completeExceptionally(new NotConnected(Refusal.UNAVAILABLE, 60_000, false, "a word of tomorrow"));
        assertEquals("a word of tomorrow", session.noAccess());
        advance(60_000);
        connect("engine-1").live();
        assertNull(session.noAccess());
    }

    @Test public void onlyTheseEndIt() {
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
        var ended = session.act("transport", NEXT, PLAYER);
        var first = new HashMap<>(link.last().body());
        link.lose(false);
        assertFalse(ended.isDone());
        advance(2000);
        connect("engine-1").live();
        first.put("ageMs", 2000L);
        assertEquals("the same id and content, two seconds old", first, link.last().body());
        link.last().reply().complete(new Reply(Outcome.DONE, Map.of("repeated", true), null));
        assertEquals(Step.DONE, ended.getNow(null).step());
        advance(120_000);
        assertEquals(1, link.asked.size());
    }

    /** Of <code>repeats</code> in api/router/examples.json, what this app does not do yet, or cannot meet. */
    private static final Set<String> NOT_YET = Set.of(
            "It had to wait for a connection"); // A new offline wish is not queued.

    @Test public void theSharedRepeats() throws IOException {
        String all = new String(Files.readAllBytes(Paths.get("../../api/router/examples.json")), StandardCharsets.UTF_8), name = "\n  \"client\": [\n";
        int start = all.indexOf(name) + name.length(), cases = 0;
        var left = new HashSet<>(NOT_YET);
        for (String line : all.substring(start, all.indexOf("\n  ]", start)).split(",?\n")) {
            var one = WatchJson.parse(line);
            if (left.remove(one.get("note"))) continue;
            repeat((String) one.get("note"), (String) one.get("wish"), (List<?>) one.get("steps"));
            cases++;
        }
        assertTrue("" + left, left.isEmpty());
        assertEquals(13, cases);
    }

    private void repeat(String note, String wish, List<?> steps) {
        openings.clear();
        timers.clear();
        session(true);
        connect("engine-1").live();
        long tap = now;
        boolean room = steps.stream().anyMatch(each -> {
            var next = ((Map<?, ?>) each).get("then");
            return "step_up".equals(next) || "volume".equals(next);
        });
        String target = room ? "output" : "input", id = room ? "o1" : "i1";
        int sent = 0;
        CompletableFuture<RouterSession.Ended> ended = null;
        for (Object each : steps) {
            var step = (Map<?, ?>) each;
            if (step.get("says") instanceof String says) {
                assertEquals(note, Step.valueOf(says.toUpperCase(Locale.ROOT)), ended.getNow(null).step());
                advance(60_000);
                assertEquals(note, sent, link.asked.size());
                return;
            }
            long at = tap + Long.parseLong(((WatchJson.Num) step.get("atMs")).token()) * 1_000_000;
            advance((at - now) / 1_000_000);
            if (ended == null) ended = session.act("transport", Map.of(target, id, "action", wish), room ? ROOM : PLAYER);
            if (step.get("sends") instanceof Map<?, ?> sends) {
                assertEquals(note + " at " + step.get("atMs"), ++sent, link.asked.size());
                var body = link.last().body();
                assertEquals(note, ((WatchJson.Num) sends.get("ageMs")).token(), String.valueOf(body.get("ageMs")));
                assertEquals(note, sends.containsKey("ask"), body.containsKey("ask"));
            } else if (step.get("hears") instanceof String hears) {
                link.last().reply().complete(hears.equals("done") ? new Reply(Outcome.DONE, Map.of(), null)
                        : new Reply(Outcome.REFUSED, null, new RouterWire.Refusal(hears, -1, null, null, 0)));
            } else if (step.containsKey("lost")) {
                link.lose(false);
            } else if (step.get("connected") instanceof String which) {
                connect(which.equals("same") ? "engine-1" : "engine-2").live();
                sent = 0;
            } else if (step.get("then") instanceof String then) {
                switch (then) {
                    case "step_up" -> session.act("output", Map.of("id", id, "percent", 45,
                            "from", Map.of(id, 40), "expect", Map.of(id, "k-1")), ROOM);
                    case "volume" -> session.slide("output", Map.of("id", id, "percent", 45), ROOM);
                    default -> session.act("transport", Map.of(target, id, "action", then), room ? ROOM : PLAYER);
                }
            } else {
                assertTrue(note, step.containsKey("nothing"));
                advance(1000); // Without a connection it looks once a second.
            }
        }
        throw new AssertionError(note);
    }

    private static Reply refused(String code) { return new Reply(Outcome.REFUSED, null, new RouterWire.Refusal(code, -1, null, null, 0)); }

    @Test public void guardedSlideHasNoIdAndOvertakesSilence() throws IOException {
        live();
        session.act("transport", Map.of("output", "o1", "action", "pause"), ROOM);
        var first = link.last().body();
        var step = WatchJson.parse("{\"id\":\"o1\",\"percent\":45,\"from\":{\"o1\":40},\"expect\":{\"o1\":\"k-1\"}}");
        session.slide("output", step, ROOM);
        assertEquals(step, link.last().body());
        assertFalse(link.last().body().containsKey("requestId"));
        link.lose(false);
        advance(2000);
        connect("engine-1").live();
        asks(1, first, 2000L);
    }

    @Test public void correctionOvertakesVolumeButNotSilence() {
        live();
        session.act("transport", Map.of("output", "o1", "action", "stop"), ROOM);
        session.act("output", Map.of("id", "o1", "percent", 30), ROOM);
        link.lose(false);
        session.act("output", Map.of("id", "o1", "correctionMs", -120), ROOM);
        advance(2000);
        connect("engine-1").live();
        assertEquals(2, link.asked.size());
        assertFalse(link.asked.get(0).body().containsKey("ask"));
        assertEquals(true, link.last().body().get("ask"));
    }

    @Test public void aStandaloneChangeHasNoInventedTarget() {
        live();
        session.act("transport", NEXT, PLAYER);
        var body = Map.<String, Object>of("changes", List.of(Map.of("kind", "createInput", "inputKind", "player", "name", "Synthetic")));
        session.apply(body, new RouterIntent(RouterIntent.Scope.NONE, false, RouterIntent.Scope.NONE));
        assertEquals(body.get("changes"), link.last().body().get("changes"));
        session.act("transport", Map.of("input", "i1", "action", "stop"), PLAYER);
        link.last().reply().complete(new Reply(Outcome.DONE, Map.of(), null));
        link.lose(false);
        advance(2000);
        connect("engine-1").live();
        assertEquals(2, link.asked.size());
        assertTrue(link.asked.get(0).body().containsKey("ask"));
        assertFalse(link.last().body().containsKey("ask"));
    }

    @Test public void aScopeMustExplicitlyCoverTheDirectTarget() {
        live();
        for (var method : RouterSession.class.getDeclaredMethods())
            if (method.getName().equals("act") || method.getName().equals("slide")) assertEquals(3, method.getParameterCount());
        try {
            session.act("transport", NEXT, ROOM);
            throw new AssertionError("Missing player");
        } catch (IllegalArgumentException expected) { /* Wrong target namespace. */ }
        try {
            session.slide("output", Map.of("id", "o1", "percent", 40), RouterIntent.Scope.NONE);
            throw new AssertionError("Missing room");
        } catch (IllegalArgumentException expected) { /* No scope. */ }
        assertTrue(link.asked.isEmpty());
    }

    @Test public void aRateLimitedRetryStaysAQuestionAfterSupersession() {
        live();
        session.act("transport", NEXT, PLAYER);
        var first = link.last().body();
        link.lose(false);
        session.act("transport", Map.of("input", "i1", "action", "stop"), PLAYER);
        advance(2000);
        connect("engine-1").live();
        asks(1, first, 2000L);
        link.last().reply().complete(refused("rate_limited"));
        advance(1000);
        asks(2, first, 3000L);
    }

    @Test public void invalidSlidesCannotCancelAStopOrSendAnything() {
        live();
        session.act("transport", Map.of("output", "o1", "action", "stop"), ROOM);
        for (var body : List.<Map<String, Object>>of(
                Map.of("id", "o1", "percent", 45, "requestId", "req-1"),
                Map.of("id", "o1", "percent", 45, "expect", Map.of("o1", "r1")),
                Map.of("id", "o1", "percent", 45, "from", Map.of("o1", 40), "expect", Map.of("o2", "r2")),
                Map.of("id", "o1", "percent", new WatchJson.Num("101")),
                Map.of("id", "o1", "correctionMs", 120))) {
            try {
                session.slide("output", body, ROOM);
                throw new AssertionError("Invalid slider step");
            } catch (IllegalArgumentException expected) { /* Not a valid step. */ }
        }
        assertEquals(1, link.asked.size());
        link.lose(false);
        session.slide("output", Map.of("id", "o1", "percent", 20L, "onlyDown", true), ROOM);
        advance(2000);
        connect("engine-1").live();
        assertEquals(1, link.asked.size());
        assertFalse(link.last().body().containsKey("ask"));
    }

    @Test public void aKnownUnsentWishIsDroppedRatherThanAskedAbout() {
        live();
        var older = session.act("transport", NEXT, PLAYER);
        link.last().reply().complete(new Reply(Outcome.NOT_SENT, null, null));
        link.lose(false);
        assertFalse(older.isDone());
        var newer = session.act("transport", Map.of("input", "i1", "action", "stop"), PLAYER);
        assertEquals(Step.NOT_DONE, older.join().step());
        assertEquals(Step.NOT_DONE, newer.join().step());
        advance(2000);
        connect("engine-1").live();
        assertTrue(link.asked.isEmpty());
    }

    @Test public void anInFlightWishKeepsItsAnswerButCannotReplayAfterANewerWish() {
        live();
        var older = session.act("transport", NEXT, PLAYER);
        var first = link.last();
        session.act("transport", Map.of("input", "i1", "action", "stop"), PLAYER);
        link.last().reply().complete(new Reply(Outcome.DONE, Map.of(), null));
        assertFalse(older.isDone());
        first.reply().complete(new Reply(Outcome.DONE, Map.of("changed", true), null));
        assertEquals(Step.DONE, older.join().step());
        assertEquals(2, link.asked.size());

        older = session.act("transport", NEXT, PLAYER);
        first = link.last();
        session.act("transport", Map.of("input", "i1", "action", "stop"), PLAYER);
        link.last().reply().complete(new Reply(Outcome.DONE, Map.of(), null));
        link.lose(false);
        advance(2000);
        connect("engine-1").live();
        asks(1, first.body(), 2000L);
        link.last().reply().complete(refused("not_received"));
        assertEquals(Step.NOT_DONE, older.join().step());
    }

    @Test public void onlyOverlappingRoomsAndPlayersCount() {
        live();
        var sameRoom = new RouterIntent.Scope(Set.of("i1"), Set.of("o1", "o2"));
        session.act("transport", NEXT, sameRoom);
        var first = link.last().body();
        session.act("transport", Map.of("input", "o1", "action", "resume"), new RouterIntent.Scope(Set.of("o1"), Set.of())); // Player IDs are not room IDs.
        session.act("transport", Map.of("input", "i2", "action", "resume"),
                new RouterIntent.Scope(Set.of("i2"), Set.of("o3")));
        link.lose(false);
        session.slide("output", Map.of("id", "o2", "percent", 45), new RouterIntent.Scope(Set.of(), Set.of("o2")));
        advance(2000);
        connect("engine-1").live();
        assertEquals(3, link.asked.size());
        var question = new HashMap<>(first);
        question.put("ask", true);
        question.put("ageMs", 2000L);
        assertEquals(question, link.asked.get(0).body());
        assertFalse(link.asked.get(1).body().containsKey("ask"));
        assertFalse(link.asked.get(2).body().containsKey("ask"));
    }

    @Test public void malformedStepMetadataAndOnlyDownDoNotOvertakeSilence() {
        for (var body : List.<Map<String, Object>>of(
                Map.of("id", "o1", "percent", 45, "from", Map.of("o1", 40)),
                Map.of("id", "o1", "percent", 45, "from", Map.of("o1", "40"), "expect", Map.of("o1", "k-1")),
                Map.of("id", "o1", "percent", 45, "from", Map.of("o1", 40), "expect", Map.of("o2", "k-1")),
                Map.of("id", "o1", "percent", 45, "from", Map.of("o1", 40), "expect", Map.of("o1", "")),
                Map.of("id", "o1", "percent", 45, "from", Map.of("o1", 40), "expect", Map.of("o1", 5)),
                Map.of("id", "o1", "percent", 45, "from", Map.of("o1", 40), "expect", Map.of("o1", "k-1"), "onlyDown", true),
                Map.of("id", "o1", "percent", 45, "from", Map.of("o1", 40), "expect", Map.of("o1", "k-1"), "onlyDown", "false"))) {
            openings.clear();
            timers.clear();
            live();
            session.act("transport", Map.of("output", "o1", "action", "stop"), ROOM);
            link.lose(false);
            session.act("output", body, ROOM);
            advance(2000);
            connect("engine-1").live();
            assertEquals(1, link.asked.size());
            assertFalse(body.toString(), link.last().body().containsKey("ask"));
            session.stop();
        }
    }

    @Test public void routerIntentRejectsWrongTypesAndLongOverflowWithoutPatternBindings() {
        assertNull(RouterIntent.direct("transport", Map.of("action", 1, "input", "i1"), PLAYER));
        assertNull(RouterIntent.direct("transport", Map.of("action", "resume", "input", 1), PLAYER));
        assertNull(RouterIntent.direct("output", Map.of("id", 1, "percent", 45), ROOM));

        var wrongRevision = RouterIntent.direct("output", Map.of("id", "o1", "percent", 45,
                "from", Map.of("o1", 40), "expect", Map.of("o1", 7)), ROOM);
        assertEquals(RouterIntent.Scope.NONE, wrongRevision.makesSound());

        var inRange = RouterIntent.direct("output", Map.of("id", "o1", "percent", 45L), ROOM);
        assertEquals(ROOM, inRange.scope());
        assertEquals(RouterIntent.Scope.NONE, inRange.makesSound());

        for (long overflow : new long[] {4_294_967_341L, -4_294_967_251L}) {
            try {
                RouterIntent.direct("output", Map.of("id", "o1", "percent", overflow), ROOM);
                throw new AssertionError("An overflowing long must not become the valid volume 45: " + overflow);
            } catch (IllegalArgumentException expected) { /* Out-of-range numeric input is refused. */ }
        }
    }

    @Test public void aComplexWriteOnlyOvertakesSilenceInItsSoundMakingScope() {
        live();
        var quiet = new RouterIntent.Scope(Set.of(), Set.of("o1"));
        var loud = new RouterIntent.Scope(Set.of(), Set.of("o2"));
        session.act("transport", Map.of("output", "o1", "action", "stop"), ROOM);
        session.act("transport", Map.of("output", "o2", "action", "stop"), new RouterIntent.Scope(Set.of(), Set.of("o2")));
        link.lose(false);
        var both = new RouterIntent.Scope(Set.of(), Set.of("o1", "o2"));
        session.apply(Map.of("changes", List.of(Map.of("kind", "unroute", "from", "i1", "to", "o1"),
                Map.of("kind", "route", "from", "i1", "to", "o2"))), new RouterIntent(both, false, loud));
        advance(2000);
        connect("engine-1").live();
        assertEquals(2, link.asked.size());
        assertFalse(link.asked.get(0).body().containsKey("ask"));
        assertTrue(link.asked.get(1).body().containsKey("ask"));
        try {
            new RouterIntent(quiet, false, loud);
            throw new AssertionError("Sound-making targets must belong to the affected scope");
        } catch (IllegalArgumentException expected) { /* Invalid caller metadata. */ }
    }

    @Test public void aGuardedGroupStepOvertakesSilenceInAMemberRoom() {
        live();
        session.act("transport", Map.of("output", "o1", "action", "stop"), ROOM);
        var first = link.last().body();
        link.lose(false);
        session.act("output", Map.of("id", "g1", "percent", 45, "from", Map.of("o1", 40, "o2", 20),
                        "expect", Map.of("g1", "g-1", "o1", "k-1", "o2", "k-2", "i1", "i-1")),
                new RouterIntent.Scope(Set.of("i1"), Set.of("g1", "o1", "o2")));
        advance(2000);
        connect("engine-1").live();
        asks(1, first, 2000L);
    }

    /** The question is the last of so many requests: about the same wish, and this old. */
    private void asks(int count, Map<String, Object> first, long age) {
        assertEquals(count, link.asked.size());
        var expected = new HashMap<>(first);
        expected.put("ask", true);
        expected.put("ageMs", age);
        assertEquals("the same id, content and engine", expected, link.last().body());
    }

    @Test public void afterTwoSecondsItAsksOneQuestionAtATime() {
        live();
        var ended = session.act("transport", NEXT, PLAYER);
        var first = link.last().body();
        advance(1999);
        assertEquals(1, link.asked.size());
        advance(1);
        asks(2, first, 2000L);
        advance(30_000);
        assertEquals("this one is still open", 2, link.asked.size());
        link.last().reply().complete(refused("still_working"));
        advance(999);
        assertEquals(2, link.asked.size());
        advance(1);
        asks(3, first, 33_000L);
        assertFalse(ended.isDone());
        link.last().reply().complete(new Reply(Outcome.DONE, Map.of("repeated", true), null));
        assertEquals(Step.DONE, ended.getNow(null).step());
    }

    @Test public void theFirstAnswerCountsAlsoAfterTheQuestion() {
        live();
        var ended = session.act("transport", NEXT, PLAYER);
        var first = link.last();
        advance(2000);
        var question = link.last();
        first.reply().complete(new Reply(Outcome.DONE, Map.of("changed", false), null));
        assertEquals(Step.DONE, ended.getNow(null).step());
        assertEquals(false, ended.getNow(null).reply().get("changed"));
        question.reply().complete(refused("not_received"));
        advance(60_000);
        assertEquals(2, link.asked.size());
        var quick = session.act("transport", NEXT, PLAYER);
        advance(1999);
        link.last().reply().complete(new Reply(Outcome.DONE, Map.of(), null));
        advance(60_000);
        assertEquals("an answer in time leaves no question", 3, link.asked.size());
        assertEquals(Step.DONE, quick.getNow(null).step());
    }

    /** The link gives up on a request after 5 seconds. */
    @Test public void theEndOfTheFirstRequestAddsNoQuestionAndDelaysNone() {
        live();
        session.act("transport", NEXT, PLAYER);
        var first = link.last();
        advance(3000);
        first.reply().complete(new Reply(Outcome.UNKNOWN, null, null));
        advance(1500);
        assertEquals("the question is open", 2, link.asked.size());
        link.last().reply().complete(refused("still_working"));
        advance(1000);
        asks(3, first.body(), 5500L);

        session.act("transport", NEXT, PLAYER);
        first = link.last();
        advance(2000);
        link.last().reply().complete(refused("still_working"));
        advance(900);
        first.reply().complete(new Reply(Outcome.UNKNOWN, null, null));
        advance(100);
        asks(6, first.body(), 3000L);
    }

    @Test public void whatIsSaidAboutTheQuestionIsNoRefusalOfTheWish() {
        for (String code : new String[]{"rate_limited", "forbidden", "outcome_unknown"}) {
            openings.clear();
            timers.clear();
            live();
            var ended = session.act("transport", NEXT, PLAYER);
            var first = link.last();
            advance(2000);
            link.last().reply().complete(refused(code));
            assertFalse(code, ended.isDone());
            advance(1000);
            assertEquals(code, code.equals("rate_limited") ? 3 : 2, link.asked.size());
            first.reply().complete(new Reply(Outcome.DONE, Map.of(), null));
            assertEquals(code, Step.DONE, ended.getNow(null).step());
        }
        live();
        var ended = session.act("transport", NEXT, PLAYER);
        advance(2000);
        link.last().reply().complete(refused("not_received"));
        assertEquals("it never arrived, and now it never can", Step.NOT_DONE, ended.getNow(null).step());
    }

    @Test public void aNewConnectionRepeatsUnlessItIsKnownToHaveArrived() {
        for (boolean arrived : new boolean[]{false, true}) {
            openings.clear();
            timers.clear();
            session(true);
            connect("engine-1").live();
            var ended = session.act("transport", NEXT, PLAYER);
            var first = new HashMap<>(link.last().body());
            advance(2000);
            if (arrived) link.last().reply().complete(refused("still_working"));
            link.lose(false);
            assertFalse(ended.isDone());
            advance(2000);
            connect("engine-1").live();
            if (arrived) asks(1, first, 4000L);
            else {
                first.put("ageMs", 4000L);
                assertEquals(first, link.last().body());
                advance(1999);
                assertEquals(1, link.asked.size());
                advance(1);
                asks(2, first, 6000L);
            }
        }
    }

    @Test public void leavingEndsTheQuestionsToo() {
        for (int millis : new int[]{1000, 2000, 2500}) {
            openings.clear();
            timers.clear();
            live();
            var ended = session.act("transport", NEXT, PLAYER);
            advance(millis);
            if (millis == 2500) link.last().reply().complete(refused("still_working"));
            int before = link.asked.size();
            session.stop();
            assertEquals(Step.UNSURE, ended.getNow(null).step());
            assertTrue(timers.isEmpty());
            advance(60_000);
            assertEquals(before, link.asked.size());
        }
    }

    @Test public void whileTheWatchBeginsAnewTheQuestionWaits() {
        live();
        session.act("transport", NEXT, PLAYER);
        var first = link.last().body();
        advance(1500);
        events.watchEnded("resync_required");
        advance(1400);
        assertEquals(1, link.asked.size());
        link.live();
        assertEquals("the first one is still open", 1, link.asked.size());
        advance(100);
        asks(2, first, 3000L);
    }

    /** It changes nothing, and its schema allows no question. */
    @Test public void nobodyAsksAboutACheck() {
        live();
        session.act("apply", Map.of("changes", List.of(), "check", true), RouterIntent.Scope.NONE);
        advance(4999);
        assertEquals(1, link.asked.size());
    }

    @Test public void laterTheAppOnlyAsks() {
        live();
        var ended = session.act("transport", NEXT, PLAYER);
        link.lose(false);
        advance(2000);
        refuse(Refusal.UNAVAILABLE, 0);
        advance(4000);
        refuse(Refusal.UNAVAILABLE, 0);
        advance(8000);
        connect("engine-1").live();
        assertEquals(true, link.last().body().get("ask"));
        assertEquals("the question has an age too", 14_000L, link.last().body().get("ageMs"));
        link.last().reply().complete(new Reply(Outcome.REFUSED, null, new RouterWire.Refusal("not_received", -1, null, null, 0)));
        assertEquals(Step.NOT_DONE, ended.getNow(null).step());
    }

    @Test public void afterARestartOrWithoutAConnectionTheWishEndsUnsure() {
        live();
        var ended = session.act("transport", NEXT, PLAYER);
        link.lose(false);
        advance(2000);
        connect("engine-2").live();
        assertEquals(Step.UNSURE, ended.getNow(null).step());
        assertTrue(link.asked.isEmpty());
        ended = session.act("transport", NEXT, PLAYER);
        link.lose(false);
        for (int i = 0; i < 20; i++) { advance(60_000); if (!openings.get(openings.size() - 1).isDone()) refuse(Refusal.UNAVAILABLE, 0); }
        assertEquals(Step.UNSURE, ended.getNow(null).step());
        assertEquals("nothing is sent without a connection", Step.NOT_DONE, session.act("transport", NEXT, PLAYER).getNow(null).step());
    }

    @Test public void aRefusalKeepsItsReason() {
        live();
        var ended = session.act("transport", NEXT, PLAYER);
        link.last().reply().complete(new Reply(Outcome.REFUSED, null, new RouterWire.Refusal("output_in_use", -1, null, "o1", 0)));
        assertEquals("output_in_use", ended.getNow(null).refusal().code());
        assertEquals("Ended REFUSED", ended.getNow(null).toString());
    }

    @Test public void aWatchThatDoesNotFitBeginsAgainButNotAllTheTime() {
        live();
        events.again();
        assertEquals(Access.WAITING, session.access());
        assertEquals("what is shown is old", Step.NOT_DONE, session.act("transport", NEXT, PLAYER).getNow(null).step());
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
        var ended = session.act("transport", NEXT, PLAYER);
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
        session.slide("output", Map.of("id", "o1", "percent", 41), ROOM);
        assertEquals(Map.of("id", "o1", "percent", 41), link.last().body());
        link.lose(false);
        session.slide("output", Map.of("id", "o1", "percent", 42), ROOM);
        advance(2000);
        connect("engine-1").live();
        assertTrue(link.asked.isEmpty());
    }
}
