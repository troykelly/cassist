package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Consumer;
import org.junit.Test;

/** The rules of the search, with FED-IN results: no network and no search of Android is tried here. */
public final class NearbyTest {
    private static final String ID = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE";

    private static final class Fed implements Nearby.Ears {
        Nearby.Heard heard;
        int stops;
        @Override public void start(Nearby.Heard next) { heard = next; }
        @Override public void stop() { stops++; }
        @Override public Nearby.Ways ways() { return places -> Map.of(); }
    }

    private final Fed ears = new Fed();
    private final List<Runnable> timers = new ArrayList<>();
    private int changes;
    private final Nearby nearby = new Nearby(ears, (delay, work) -> {
        assertEquals(Nearby.PATIENCE_MS, delay);
        timers.add(work);
        return () -> timers.remove(work);
    }, () -> changes++);

    private static Offer offer(String name, String... addresses) throws Exception {
        var ips = new ArrayList<InetAddress>();
        for (String one : addresses) ips.add(InetAddress.getByName(one));
        return Offer.of(name, ips, 8443, Map.of("txtvers", bytes("1"), "id", bytes(ID), "protovers", bytes("1")));
    }

    private static byte[] bytes(String text) { return text.getBytes(StandardCharsets.UTF_8); }

    @Test public void everySharedExample() throws Exception {
        var examples = WatchJson.list(WatchJson.parse(new String(Files.readAllBytes(Paths.get("../../api/discovery/announcements.json")), StandardCharsets.UTF_8)).get("examples"), 100);
        assertEquals(25, examples.size());
        int replacements = 0;
        for (Object one : examples) {
            var example = WatchJson.obj(one);
            String what = (String) example.get("what"), expected = (String) example.get("expected");
            nearby.start();
            int seen = 0;
            for (Object said : WatchJson.list(example.get("announcements"), 10)) {
                var announcement = WatchJson.obj(said);
                var text = new HashMap<String, byte[]>();
                WatchJson.obj(announcement.get("txt")).forEach((key, value) -> text.put(key, bytes((String) value)));
                var addresses = new ArrayList<InetAddress>();
                for (Object address : WatchJson.list(announcement.get("addresses"), 10)) addresses.add(InetAddress.getByName((String) address));
                String name = (String) announcement.get("name");
                int port = Integer.parseInt(((WatchJson.Num) announcement.get("port")).token());
                ears.heard.says(name, Offer.of(name, addresses, port, text));
                seen = nearby.offers().size();
                if (announcement.containsKey("goodbye")) ears.heard.gone(name);
            }
            var offers = nearby.offers();
            int wanted = expected.startsWith("offer both") ? 2 : expected.startsWith("offer") || expected.startsWith("no token") ? 1 : 0;
            assertEquals(what, wanted, offers.size());
            if (expected.startsWith("remove")) assertEquals(what, 1, seen);
            if (expected.contains("192.168.77.20")) assertTrue(what, places(offers.get(0)).contains("https://192.168.77.20:8443"));
            if (what.equals("one Cassist, a new address")) {
                assertEquals(what, List.of("https://192.168.77.99:8443"), places(offers.get(0)));
                replacements++;
            }
        }
        assertEquals("replacement fixture count", 1, replacements);
    }

    private static List<String> places(Offer offer) { return offer.at().stream().map(one -> one.uri().toString()).toList(); }

    @Test public void anAddressThatIsAnnouncedTwiceCountsOnce() throws Exception {
        nearby.start();
        ears.heard.says("Cassist", offer("Cassist", "192.168.7.9"));
        int before = changes;
        ears.heard.says("Cassist", offer("Cassist", "192.168.7.9"));
        assertEquals("nothing new", before, changes);
        ears.heard.says("Cassist (2)", offer("Cassist (2)", "192.168.7.9", "192.168.7.10"));
        assertEquals(2, nearby.offers().get(0).at().size());
    }

    @Test public void onlyAddressesOfHomesAreKept() throws Exception {
        assertEquals(List.of("https://192.168.7.9:8443", "https://[fd00::1:0:0:9]:8443", "https://10.0.0.3:8443"),
                places(offer("a", "192.168.7.9", "fe80::1", "fd00::1:0:0:9", "1.1.1.1", "10.0.0.3")));
        assertEquals(List.of("https://10.0.0.3"), places(Offer.of("a", List.of(InetAddress.getByName("10.0.0.3")), 443,
                Map.of("txtvers", bytes("1"), "ID", bytes(ID), "protovers", bytes("1")))));
    }

    /** <code>lists</code> of api/app-wire/found-address.examples.json. */
    @Test public void theSharedLists() throws Exception {
        var shared = WatchJson.parse(new String(Files.readAllBytes(Paths.get("../../api/app-wire/found-address.examples.json")), StandardCharsets.UTF_8));
        var keys = WatchJson.obj(shared.get("keys"));
        var lists = WatchJson.list(shared.get("lists"), 100);
        assertTrue(lists.size() >= 4);
        for (Object one : lists) {
            var example = WatchJson.obj(one);
            var own = new HashMap<String, String>();
            if (example.containsKey("pairedKeys")) for (Object key : WatchJson.list(example.get("pairedKeys"), 10))
                own.put((String) keys.get(key), (String) WatchJson.obj(example.get("pairedNames")).get(key));
            nearby.own(own);
            nearby.start();
            int number = 0;
            for (Object said : WatchJson.list(example.get("announcements"), 10)) {
                var announcement = WatchJson.obj(said);
                var addresses = new ArrayList<InetAddress>();
                for (Object address : WatchJson.list(announcement.get("addresses"), 50)) addresses.add(InetAddress.getByName((String) address));
                String id = String.valueOf(keys.getOrDefault(announcement.get("id"), announcement.get("id")));
                // In a network, a second one gets a number behind its name, but here each stands for itself.
                ears.heard.says("" + ++number, Offer.of((String) announcement.get("name"), addresses, 8443,
                        Map.of("txtvers", bytes("1"), "id", bytes(id), "protovers", bytes("1"))));
            }
            var expected = WatchJson.list(example.get("expected"), 10);
            assertEquals(expected.size(), nearby.offers().size());
            for (int i = 0; i < expected.size(); i++) {
                var row = WatchJson.obj(expected.get(i));
                var offer = nearby.offers().get(i);
                assertEquals(keys.get(row.get("id")), offer.id());
                assertEquals(row.get("name"), offer.name());
                assertEquals(row.get("sameName"), nearby.nameTwice(offer));
                assertEquals(row.get("own"), nearby.own(offer.id()));
            }
        }
    }

    @Test public void aNameFromOutsideCannotPlayTricks() throws Exception {
        assertEquals("abc", offer("a\u202eb\nc\u0000", "10.0.0.3").name());
        assertEquals("Cassist", offer("\u200b \u202e", "10.0.0.3").name());
        assertEquals(63, offer("x".repeat(500), "10.0.0.3").name().length());
        assertNull(Offer.of("a", List.of(InetAddress.getByName("10.0.0.3")), 8443, new HashMap<>(Map.of("txtvers", new byte[0]))));
        var empty = new HashMap<String, byte[]>();
        empty.put("txtvers", null); // Android gives null for a key without a value.
        assertNull(Offer.of("a", List.of(InetAddress.getByName("10.0.0.3")), 8443, empty));
    }

    @Test public void twoWithOneNameAreMarked() throws Exception {
        nearby.start();
        String[] names = {"Synthetic house", "Synthetic studio", "synthetic house (2)"};
        for (int i = 0; i < 3; i++) {
            var one = offer(names[i], "10.0.0." + (i + 1));
            ears.heard.says(names[i], new Offer("" + i, one.name(), one.at()));
        }
        assertEquals(List.of("Synthetic house", "synthetic house (2)", "Synthetic studio"), nearby.offers().stream().map(Offer::name).toList());
        assertEquals(List.of(true, true, false), nearby.offers().stream().map(nearby::nameTwice).toList());
    }

    @Test public void itSaysNoneAfterAWhileAndGoesOnListening() throws Exception {
        nearby.start();
        assertEquals(Nearby.State.LOOKING, nearby.state());
        timers.get(0).run();
        assertEquals(Nearby.State.NONE, nearby.state());
        ears.heard.says("a", offer("a", "10.0.0.1"));
        assertEquals(Nearby.State.FOUND, nearby.state());
        ears.heard.gone("a");
        assertEquals(Nearby.State.NONE, nearby.state());
        assertEquals(3, changes);
        ears.heard.gone("a");
        ears.heard.says("b", null);
        assertEquals("nothing new", 3, changes);
    }

    @Test public void withoutWifiThereIsNothingToFind() throws Exception {
        nearby.start();
        ears.heard.says("a", offer("a", "10.0.0.1"));
        timers.get(0).run();
        ears.heard.network(false);
        assertEquals(Nearby.State.NO_NETWORK, nearby.state());
        assertTrue(nearby.offers().isEmpty());
        ears.heard.network(true);
        assertEquals("the patience begins again", Nearby.State.LOOKING, nearby.state());
        assertEquals("one timer at a time", 1, timers.size());
    }

    @Test public void nothingIsHeardAfterTheScreenIsGone() throws Exception {
        nearby.start();
        var old = ears.heard;
        old.says("a", offer("a", "10.0.0.1"));
        nearby.stop();
        nearby.stop();
        assertEquals(1, ears.stops);
        assertTrue(timers.isEmpty());
        int before = changes;
        old.says("b", offer("b", "10.0.0.2"));
        old.network(false);
        old.gone("a");
        nearby.start();
        old.says("b", offer("b", "10.0.0.2"));
        assertEquals(before, changes);
        assertTrue(nearby.offers().isEmpty());
        ears.heard.says("a", offer("a", "10.0.0.1"));
        old.gone("a");
        assertEquals(1, nearby.offers().size());
        ears.heard.network(false);
        nearby.start();
        assertEquals(Nearby.State.LOOKING, nearby.state());
    }

    @Test public void aLostResolveCannotPublishAndItsReplacementStillRuns() {
        var asked = new ArrayList<String>();
        var replies = new ArrayList<Consumer<Runnable>>();
        var published = new ArrayList<String>();
        var resolves = new NearbyResolves<String>((service, answer) -> {
            asked.add(service);
            replies.add(answer);
        });
        resolves.found("same", "old");
        resolves.found("same", "queued-old");
        resolves.lost("same");
        resolves.found("same", "replacement");
        resolves.found("other", "other");
        assertEquals(List.of("old"), asked);

        replies.get(0).accept(() -> published.add("old"));
        assertTrue(published.isEmpty());
        assertEquals(List.of("old", "replacement"), asked);
        replies.get(0).accept(() -> published.add("duplicate"));
        replies.get(1).accept(() -> { }); // Replacement resolution failed.
        assertEquals(List.of("old", "replacement", "other"), asked);
        replies.get(2).accept(() -> published.add("other"));
        assertEquals(List.of("other"), published);
    }

    @Test public void aNewFinderDoesNotWaitForARetiredFindersMissingReply() {
        var asked = new ArrayList<String>();
        var replies = new ArrayList<Consumer<Runnable>>();
        var published = new ArrayList<String>();
        NearbyResolves.Ask<String> nsd = (service, answer) -> {
            asked.add(service);
            replies.add(answer);
        };
        var retired = new NearbyResolves<>(nsd);
        retired.found("old", "old");
        retired.found("pending", "pending");
        retired.end();
        var current = new NearbyResolves<>(nsd);
        current.found("new", "new");
        assertEquals(List.of("old", "new"), asked);
        replies.get(1).accept(() -> published.add("new"));
        assertEquals(List.of("new"), published);
        replies.get(0).accept(() -> published.add("old"));
        assertEquals(List.of("new"), published);
        assertEquals(List.of("old", "new"), asked);
    }

    @Test public void oneDeviceCannotFillThePhone() throws Exception {
        nearby.start();
        for (int i = 0; i < 100; i++) ears.heard.says("n" + i, new Offer("" + i, "n" + i, offer("a", "10.0.0.1").at()));
        assertEquals(Nearby.MOST, nearby.offers().size());
        ears.heard.says("n0", new Offer("0", "n0", offer("a", "10.0.0.9").at()));
        assertEquals("a known one can still change", List.of("https://10.0.0.9:8443"), places(nearby.offers().get(0)));
        assertFalse(nearby.offers().stream().anyMatch(one -> one.name().equals("n99")));
    }
}
