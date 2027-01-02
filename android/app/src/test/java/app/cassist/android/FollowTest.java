package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Player.NotConnected;
import app.cassist.android.Player.Refusal;
import java.net.InetAddress;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.concurrent.CompletableFuture;
import java.util.function.Supplier;
import javax.net.SocketFactory;
import org.junit.Test;

/** The rules of following, with FED-IN announcements and answers: no network and no search of Android is tried here. */
public final class FollowTest {
    private static final String ID = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE", OTHER = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAI";
    private static final LocalOrigin HOME = place("192.168.77.10");

    private static final class Link implements RouterConnection {
        @Override public String instance() { return "engine-1"; }
        @Override public CompletableFuture<RouterLink.Reply> watch() { throw new AssertionError(); }
        @Override public CompletableFuture<RouterLink.Reply> ask(String operation, Map<String, Object> body) { throw new AssertionError(); }
        @Override public CompletableFuture<Void> close() { throw new AssertionError("Whoever asked for it closes it"); }
    }

    private final class Ears implements Nearby.Ears {
        Nearby.Heard heard;
        List<LocalOrigin> considered = List.of();
        @Override public void start(Nearby.Heard next) { heard = next; announce.forEach((name, offer) -> next.says(name, offer)); }
        @Override public void stop() { heard = null; }
        @Override public Nearby.Ways ways() {
            return places -> {
                considered = List.copyOf(places);
                var ways = new LinkedHashMap<LocalOrigin, DirectLocalSession.Binding>();
                if (heard != null) for (var one : places) if (one.host().startsWith("192.168.77.")) ways.put(one, DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), one.literal()));
                return ways;
            };
        }
    }

    private interface Answer { NotConnected next(); }

    private final Map<String, Offer> announce = new LinkedHashMap<>();
    /** What each address says. One that is not here says nothing; one that gives null is the paired Cassist. */
    private final Map<LocalOrigin, Answer> network = new HashMap<>();
    private final Map<LocalOrigin, List<Long>> tries = new HashMap<>();
    private final List<LocalOrigin> order = new ArrayList<>(), saved = new ArrayList<>();
    private final Ears ears = new Ears();
    private long now = 5_000_000_000L;
    private CompletableFuture<RouterConnection> late;
    private LocalOrigin lateAt;
    private int cancelled;
    private Follow follow = follow(null);

    private static LocalOrigin place(String host) { return LocalOrigin.parse(URI.create("https://" + host + ":8443")); }

    private static Offer offer(String id, String... hosts) throws Exception {
        var ips = new ArrayList<InetAddress>();
        for (String one : hosts) ips.add(InetAddress.getByName(one));
        return Offer.of("Cassist", ips, 8443, Map.of("txtvers", bytes("1"), "id", bytes(id), "protovers", bytes("1")));
    }

    private static byte[] bytes(String text) { return text.getBytes(StandardCharsets.UTF_8); }

    private Follow follow(LocalOrigin followed) { return follow(HOME, followed); }

    private Follow follow(LocalOrigin trusted, LocalOrigin followed) { return follow(trusted, followed, followed != null); }

    private Follow follow(LocalOrigin trusted, LocalOrigin followed, boolean moved) {
        return new Follow(this::line, trusted, followed, moved, () -> null, ID, ears, () -> now, new Random(7), saved::add);
    }

    private RouterConnection.Connector line(LocalOrigin place, Supplier<DirectLocalSession.Binding> way) {
        return (reader, events) -> {
            tries.computeIfAbsent(place, one -> new ArrayList<>()).add(now);
            order.add(place);
            var result = new CompletableFuture<RouterConnection>();
            if (late != null && place.equals(lateAt)) return new RouterLink.Opening(late, () -> cancelled++);
            // The way of the pairing comes from outside and is null here; any other must be there.
            if (!place.uri().equals(HOME.uri()) && place.host().startsWith("192.168.77.")) assertTrue(place.host(), way.get() != null);
            var answer = network.getOrDefault(place, () -> says(Refusal.UNAVAILABLE)).next();
            if (answer == null) result.complete(new Link()); else result.completeExceptionally(answer);
            return new RouterLink.Opening(result, () -> { });
        };
    }

    private static NotConnected says(Refusal why) { return new NotConnected(why, 0); }
    private static NotConnected busy(long seconds) { return new NotConnected(Refusal.UNAVAILABLE, seconds * 1000); }

    /** One attempt of the session. Null: it is connected. */
    private NotConnected round() {
        var opened = follow.open(new RouterReader(), null).link();
        assertTrue("one after the other", opened.isDone());
        if (!opened.isCompletedExceptionally()) return null;
        try { opened.join(); throw new AssertionError(); }
        catch (RuntimeException failed) { return (NotConnected) failed.getCause(); }
    }

    /** Rounds with two seconds between them, as if the pauses never grew. */
    private boolean connects(int seconds) {
        for (long end = now + seconds * 1_000_000_000L; now < end; now += 2_000_000_000L) if (round() == null) return true;
        return false;
    }

    private List<Long> tries(String host) { return tries.getOrDefault(place(host), List.of()); }

    private static int number(Object value) { return Integer.parseInt(((WatchJson.Num) value).token()); }

    /** api/app-wire/follow-address.examples.json, shared with all clients. */
    @Test public void everySharedExample() throws Exception {
        var examples = WatchJson.list(WatchJson.parse(new String(Files.readAllBytes(Paths.get("../../api/app-wire/follow-address.examples.json")), StandardCharsets.UTF_8)).get("examples"), 50);
        assertEquals(5, examples.size());
        for (Object each : examples) for (int seed = 0; seed < 20; seed++) {
            var example = WatchJson.obj(each);
            String name = (String) example.get("name");
            var before = WatchJson.obj(example.get("before"));
            var expected = WatchJson.obj(example.get("expected"));
            announce.clear(); network.clear(); tries.clear(); saved.clear(); ears.heard = null;
            var trusted = origin(before.get("trusted"));
            assertNull(name, before.get("followed"));
            var asked = new HashMap<LocalOrigin, Integer>();
            for (Object any : WatchJson.list(example.get("network"), 10)) {
                var one = WatchJson.obj(any);
                var place = origin(one.get("address"));
                // PlayerLinkTest proves with real certificates that their dates do not count. Here it only must be a word that is known.
                assertTrue(name, one.get("certificateDates") == null || List.of("ended", "future").contains(one.get("certificateDates")));
                if (Boolean.TRUE.equals(one.get("announced"))) announce.put(place.host(), offer("provisioned".equals(one.get("key")) ? ID : OTHER, place.host()));
                Object answers = one.get("answers");
                boolean always = Boolean.TRUE.equals(one.get("always"));
                network.put(place, () -> {
                    int count = asked.merge(place, 1, Integer::sum);
                    if ("nothing".equals(answers)) return says(Refusal.UNAVAILABLE);
                    if ("valid hello".equals(answers)) return null;
                    assertEquals(name, 503, number(answers));
                    if (!always && count > number(one.get("afterTries"))) return null;
                    return busy(number(one.get("retryAfter")));
                });
            }
            var chance = new Random(seed);
            follow = new Follow(this::line, trusted, null, false, () -> null, ID, ears, () -> now, chance, saved::add);
            assertTrue(name, connects(300));
            assertNull("connected, so nobody listens", ears.heard);
            var to = origin(expected.get("connectedTo"));
            assertEquals(name, to.uri(), order.get(order.size() - 1).uri());
            var after = WatchJson.obj(expected.get("after"));
            assertEquals(name, after.get("followed") == null ? null : origin(after.get("followed")).uri(), follow.followed() == null ? null : follow.followed().uri());
            assertEquals(name, follow.followed() == null ? 0 : 1, saved.size());
            int counted = tries.entrySet().stream().filter(one -> !one.getKey().uri().equals(trusted.uri())).mapToInt(one -> one.getValue().size()).sum();
            var copy = tries("192.168.77.20");
            if (copy.size() == 2) counted--; // The second one at a busy address does not count.
            assertTrue(name + " " + counted, counted <= number(expected.get("countedAtMost")));
            if (expected.containsKey("connectionsToCopyAtMost")) assertTrue(name, copy.size() <= number(expected.get("connectionsToCopyAtMost")));
            if (expected.containsKey("secondsBetweenTriesAtCopyAtLeast") && copy.size() > 1)
                assertTrue(name, copy.get(1) - copy.get(0) >= number(expected.get("secondsBetweenTriesAtCopyAtLeast")) * 1_000_000_000L);
            if (expected.containsKey("busyAnswersAtTrustedBeforeFirstNewAddress"))
                assertTrue(name, tries.get(trusted).stream().filter(at -> at <= tries.get(to).get(0)).count() >= number(expected.get("busyAnswersAtTrustedBeforeFirstNewAddress")));
        }
    }

    private static LocalOrigin origin(Object text) { return LocalOrigin.parse(URI.create("https://" + text)); }

    @Test public void theAddressOfThePairingComesFirstAndItAloneIsAskedWhenItWorks() throws Exception {
        announce.put("a", offer(ID, "192.168.77.30"));
        network.put(HOME, () -> null);
        network.put(place("192.168.77.30"), () -> null);
        assertNull(round());
        assertNull("nobody listens", ears.heard);
        assertEquals(1, order.size());
        assertTrue(saved.isEmpty());
    }

    @Test public void anotherKeyIsNeverFollowed() throws Exception {
        announce.put("a", offer(OTHER, "192.168.77.30"));
        network.put(place("192.168.77.30"), () -> null);
        assertFalse(connects(700));
        assertTrue(tries("192.168.77.30").isEmpty());
    }

    @Test public void onlyFourInTenMinutesAndAFalseOneRestsThatLong() throws Exception {
        for (int n = 30; n < 60; n++) {
            announce.put("a" + n, offer(ID, "192.168.77." + n));
            network.put(place("192.168.77." + n), () -> says(Refusal.NOT_CONFIRMED));
        }
        assertFalse(connects(599));
        assertEquals(4, order.stream().filter(one -> !one.uri().equals(HOME.uri())).count());
        assertFalse(connects(599));
        assertEquals(8, order.stream().filter(one -> !one.equals(HOME)).count());
        tries.forEach((place, at) -> {
            for (int n = 1; n < at.size() && !place.equals(HOME); n++) assertTrue(place.host(), at.get(n) - at.get(n - 1) >= 600_000_000_000L);
        });
    }

    @Test public void aCertificateThatIsNotReadyCostsFifteenSeconds() throws Exception {
        announce.put("a", offer(ID, "192.168.77.30"));
        int[] count = {0};
        network.put(place("192.168.77.30"), () -> ++count[0] < 3 ? says(Refusal.UNAVAILABLE) : null);
        assertTrue(connects(60));
        var at = tries("192.168.77.30");
        assertEquals(3, at.size());
        for (int n = 1; n < 3; n++) assertTrue(at.get(n) - at.get(n - 1) >= 15_000_000_000L);
    }

    @Test public void aFollowedOneIsTriedAfterThePairingAndLosesItsPlaceOnlyToOneThatWorks() throws Exception {
        follow = follow(place("192.168.77.40"));
        announce.put("a", offer(ID, "192.168.77.30", "192.168.77.40"));
        assertEquals(Refusal.UNAVAILABLE, round().refusal);
        assertEquals(List.of(HOME.uri(), place("192.168.77.40").uri(), place("192.168.77.30").uri()), order.stream().map(LocalOrigin::uri).toList());
        assertEquals(place("192.168.77.40").uri(), follow.followed().uri());
        network.put(place("192.168.77.30"), () -> null);
        assertTrue(connects(60));
        assertEquals(List.of(place("192.168.77.30").uri()), saved.stream().map(LocalOrigin::uri).toList());
    }

    @Test public void whoDoesNotKnowThePhoneEndsNothingAlone() throws Exception {
        follow = follow(place("192.168.77.40"));
        network.put(place("192.168.77.40"), () -> says(Refusal.UNAUTHORIZED));
        var said = round();
        assertEquals(Refusal.UNAUTHORIZED, said.refusal);
        assertTrue(said.goesOn);
        network.put(HOME, () -> says(Refusal.UNAUTHORIZED));
        said = round();
        assertEquals(Refusal.UNAUTHORIZED, said.refusal);
        assertFalse("both have said it", said.goesOn);
        follow = follow(null);
        order.clear();
        assertFalse("nobody else to ask", round().goesOn);
        assertEquals(1, order.size());
    }

    @Test public void aNewAddressEndsNothingEither() throws Exception {
        announce.put("a", offer(ID, "192.168.77.30"));
        network.put(place("192.168.77.30"), () -> says(Refusal.UNAUTHORIZED));
        round(); // It only begins to listen.
        var said = round();
        said = said.refusal == Refusal.UNAUTHORIZED ? said : round();
        assertTrue(tries("192.168.77.30").size() == 1);
        assertTrue(saved.isEmpty());
        assertFalse(connects(599));
        assertEquals(1, tries("192.168.77.30").size());
    }

    @Test public void aPersonMayAskForMoreButOncePerMinute() throws Exception {
        for (int n = 30; n < 60; n++) {
            announce.put("a" + n, offer(ID, "192.168.77." + n));
            network.put(place("192.168.77." + n), () -> says(Refusal.NOT_CONFIRMED));
        }
        connects(20);
        follow.person();
        connects(20);
        follow.person();
        connects(20);
        assertEquals(8, order.stream().filter(one -> !one.uri().equals(HOME.uri())).count());
    }

    @Test public void aNameOrAnAddressOutsideIsNotFollowed() throws Exception {
        announce.put("a", offer(ID, "192.168.77.30"));
        network.put(place("192.168.77.30"), () -> null);
        follow = follow(LocalOrigin.parse(URI.create("https://player.local")), null);
        assertFalse(connects(30));
        assertNull(ears.heard);
        follow = follow(null);
        announce.put("a", offer(ID, "10.0.0.9")); // Not in a network of this phone.
        assertFalse(connects(30));
        assertTrue(tries.keySet().stream().noneMatch(one -> one.host().equals("10.0.0.9")));
    }

    @Test public void whatComesAfterTheEndSavesNothing() throws Exception {
        announce.put("a", offer(ID, "192.168.77.30"));
        lateAt = place("192.168.77.30");
        late = new CompletableFuture<>();
        var opening = follow.open(new RouterReader(), null);
        assertEquals("the new address is under way", List.of(HOME, lateAt), order);
        opening.cancel().run();
        follow.rest();
        assertEquals(1, cancelled);
        assertNull(ears.heard);
        var link = new Link();
        late.complete(link);
        assertSame(link, opening.link().join()); // Who asked for it closes it.
        assertTrue(saved.isEmpty());
        assertNull(follow.followed());
    }

    @Test public void aBusyOneGetsOneMoreTryThatDoesNotCountAndWaitsAsAsked() throws Exception {
        announce.put("busy", offer(ID, "192.168.77.20"));
        network.put(place("192.168.77.20"), () -> busy(100));
        assertFalse(connects(98));
        assertEquals(1, tries("192.168.77.20").size());
        for (int n = 30; n < 60; n++) {
            announce.put("a" + n, offer(ID, "192.168.77." + n));
            network.put(place("192.168.77." + n), () -> says(Refusal.NOT_CONFIRMED));
        }
        ears.heard = null;
        follow.rest();
        assertFalse(connects(400));
        assertEquals("then it waits ten minutes like any other", 2, tries("192.168.77.20").size());
        assertEquals("one that was busy, its second try, and three others", 5, order.stream().filter(one -> !one.equals(HOME)).count());
    }

    @Test public void aPersonClearsFailurePenaltiesButNotRetryAfter() throws Exception {
        String waiting = "192.168.77.20", failed = "192.168.77.30";
        announce.put("busy", offer(ID, waiting));
        network.put(place(waiting), () -> busy(100));
        long start = now;
        round();
        assertEquals(1, tries(waiting).size());

        ears.heard.says("failed", offer(ID, failed));
        network.put(place(failed), () -> says(Refusal.NOT_CONFIRMED));
        now = start + 2_000_000_000L;
        round();
        assertEquals(1, tries(failed).size());

        now = start + 20_000_000_000L;
        follow.person();
        round();
        assertEquals("still waiting as asked", 1, tries(waiting).size());
        assertEquals("failure penalty cleared", 2, tries(failed).size());

        now = start + 100_000_000_000L;
        round();
        assertEquals("eligible at Retry-After", 2, tries(waiting).size());
    }

    @Test public void aSecondBusyAnswerKeepsItsOwnWaitWhenThePenaltyEnds() throws Exception {
        String host = "192.168.77.20";
        announce.put("busy", offer(ID, host));
        network.put(place(host), () -> busy(100));
        round();
        now += 100_000_000_000L;
        round();
        assertEquals(2, tries(host).size());
        now += 20_000_000_000L;
        follow.person();
        round();
        assertEquals("the second Retry-After still applies", 2, tries(host).size());
        now += 80_000_000_000L;
        round();
        assertEquals("only the penalty ended early", 3, tries(host).size());
    }

    @Test public void aCappedWaitStillGetsItsFreeTryAtTenMinutes() throws Exception {
        String host = "192.168.77.20";
        announce.put("busy", offer(ID, host));
        network.put(place(host), () -> busy(86400));
        round();
        now += 590_000_000_000L;
        follow.person();
        for (int n = 30; n < 35; n++) ears.heard.says("a" + n, offer(ID, "192.168.77." + n));
        assertFalse(connects(8));
        assertEquals("four counted attempts", 5, order.stream().filter(one -> !one.equals(HOME)).count());
        now += 1_000_000_000L;
        round();
        assertEquals(1, tries(host).size());
        now += 1_000_000_000L;
        round();
        assertEquals("free even with a full count and a fresh address", 2, tries(host).size());
    }

    @Test public void anUnusedFreeTryExpiresOneWindowAfterTheCappedWait() throws Exception {
        String host = "192.168.77.20";
        announce.put("busy", offer(ID, host));
        network.put(place(host), () -> busy(86400));
        round();
        ears.heard.gone("busy");
        now += 1_190_000_000_000L;
        for (int n = 30; n < 34; n++) ears.heard.says("a" + n, offer(ID, "192.168.77." + n));
        assertFalse(connects(8));
        assertEquals(5, order.stream().filter(one -> !one.equals(HOME)).count());
        for (int n = 30; n < 34; n++) ears.heard.gone("a" + n);
        now += 2_000_000_000L;
        ears.heard.says("busy", offer(ID, host));
        round();
        assertEquals("no free turn after the extra window", 1, tries(host).size());
        follow.person();
        round();
        assertEquals("still eligible as a counted address", 2, tries(host).size());
    }

    @Test public void aFullSearchStillTakesUpdatesAndForgetsLostServices() throws Exception {
        var outside = offer(ID, "10.0.0.9");
        var local = offer(ID, "192.168.77.20");
        for (int n = 0; n < Nearby.MOST; n++) announce.put("a" + n, outside);
        for (int n = 0; n < Nearby.MOST; n++) announce.put("extra" + n, local);
        round();
        assertEquals("bound the list before checking the network", Nearby.MOST, ears.considered.size());
        assertEquals(List.of(HOME), order);
        ears.heard.says("a0", local);
        round();
        assertEquals(1, tries("192.168.77.20").size());
        ears.heard.says("a0", offer(OTHER, "192.168.77.21"));
        ears.heard.says("extra0", offer(ID, "192.168.77.22"));
        round();
        assertEquals(1, tries("192.168.77.22").size());
        ears.heard.gone("extra0");
        ears.heard.says("extra1", offer(ID, "192.168.77.23"));
        round();
        assertEquals(1, tries("192.168.77.23").size());
        ears.heard.network(false);
        ears.heard.network(true);
        round();
        assertTrue(ears.considered.isEmpty());
    }

    @Test public void aStoredOneIsLeftAloneAsLongAsItAsked() {
        network.put(HOME, () -> busy(100));
        round();
        long from = now;
        assertFalse(connects(300));
        for (long at : tries("192.168.77.10").subList(1, tries("192.168.77.10").size())) assertTrue(at - from >= 100_000_000_000L);
        assertEquals(3, tries("192.168.77.10").size());
    }

    @Test public void aFollowedOneThatWorksIsFoundAlthoughTheOldAddressDoesNotKnowThePhone() {
        follow = follow(place("192.168.77.40"));
        network.put(HOME, () -> says(Refusal.UNAUTHORIZED));
        network.put(place("192.168.77.40"), () -> null);
        assertNull(round());
        assertTrue("it is stored already", saved.isEmpty());
    }

    @Test public void aNewRoundEndsTheOldOne() {
        lateAt = HOME;
        var first = late = new CompletableFuture<>();
        var one = follow.open(new RouterReader(), null);
        late = null;
        network.put(HOME, () -> null);
        assertNull(round());
        assertEquals("the old attempt was told to end", 1, cancelled);
        var link = new Link();
        first.complete(link);
        assertSame("who asked closes it", link, one.link().join());
        assertEquals(2, order.size());
        assertTrue(saved.isEmpty());
    }

    @Test public void onlyWhereItWasProvenLastAWrongKeyIsSaid() throws Exception {
        var next = place("192.168.77.40");
        for (boolean moved : new boolean[]{false, true}) for (boolean atNext : new boolean[]{false, true}) {
            follow = follow(HOME, next, moved);
            ears.heard = null;
            network.clear();
            network.put(atNext ? next : HOME, () -> says(Refusal.NOT_CONFIRMED));
            assertEquals("it has only begun to listen", Refusal.UNAVAILABLE, round().refusal);
            assertEquals(moved + " " + atNext, moved == atNext ? Refusal.NOT_CONFIRMED : Refusal.UNAVAILABLE, round().refusal);
        }
        follow = follow(null);
        ears.heard = null;
        network.clear();
        announce.put("a", offer(ID, "192.168.77.30"));
        network.put(place("192.168.77.30"), () -> says(Refusal.NOT_CONFIRMED));
        for (int n = 0; n < 5; n++, now += 20_000_000_000L) assertEquals("anybody can announce one", Refusal.UNAVAILABLE, round().refusal);
        assertEquals(1, tries("192.168.77.30").size());
    }

    @Test public void theRightKeyElsewhereMeansThatNothingIsWrong() {
        var next = place("192.168.77.40");
        follow = follow(HOME, next, false);
        network.put(HOME, () -> says(Refusal.NOT_CONFIRMED));
        network.put(next, () -> busy(30));
        round();
        for (int n = 0; n < 10; n++, now += 2_000_000_000L) assertEquals(Refusal.UNAVAILABLE, round().refusal);
        network.put(next, () -> says(Refusal.UPDATE_NEEDED));
        now += 20_000_000_000L;
        assertEquals(Refusal.UPDATE_NEEDED, round().refusal);
    }

    @Test public void aBusyAnswerDoesNotHideAChangeForEver() {
        var next = place("192.168.77.40");
        for (boolean silent : new boolean[]{true, false}) {
            follow = follow(HOME, next, false);
            ears.heard = null;
            network.put(HOME, () -> says(Refusal.NOT_CONFIRMED));
            network.put(next, () -> busy(30));
            round();
            now += 40_000_000_000L;
            network.put(next, () -> says(silent ? Refusal.UNAVAILABLE : Refusal.NOT_CONFIRMED));
            assertEquals("only an answer ends it early", silent ? Refusal.UNAVAILABLE : Refusal.NOT_CONFIRMED, round().refusal);
            if (!silent) continue;
            now += 1_159_000_000_000L;
            assertEquals("just under 20 minutes", Refusal.UNAVAILABLE, round().refusal);
            now += 1_000_000_000L;
            assertEquals(Refusal.NOT_CONFIRMED, round().refusal);
        }
    }

    @Test public void whereItWorkedLastIsStored() {
        var next = place("192.168.77.40");
        follow = follow(HOME, next, true);
        network.put(HOME, () -> null);
        assertNull(round());
        assertNull(round());
        network.clear();
        network.put(next, () -> null);
        assertNull(round());
        assertNull(round());
        assertEquals("only when it is another place", List.of(HOME.uri(), next.uri()), saved.stream().map(LocalOrigin::uri).toList());
    }

    @Test public void noAccessForNowIsSaidUntilItIsTimeToAskAgain() {
        network.put(HOME, () -> new NotConnected(Refusal.UNAVAILABLE, 60_000, false, "limit_unknown"));
        for (int n = 0; n < 30; n++, now += 2_000_000_000L) assertEquals("limit_unknown", round().noAccess);
        assertEquals(1, order.size());
        network.clear();
        assertNull("now nobody answers", round().noAccess);
    }
}
