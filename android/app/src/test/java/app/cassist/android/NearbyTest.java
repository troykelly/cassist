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
import org.junit.Test;

/** The rules of the search, with FED-IN results: no network and no search of Android is tried here. */
public final class NearbyTest {
    private static final String ID = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE";

    private static final class Fed implements Nearby.Ears {
        Nearby.Heard heard;
        int stops;
        @Override public void start(Nearby.Heard next) { heard = next; }
        @Override public void stop() { stops++; }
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
        var examples = WatchJson.list(WatchJson.parse(Files.readString(Paths.get("../../api/discovery/announcements.json"))).get("examples"), 100);
        assertEquals(25, examples.size());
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
            if (expected.contains("192.168.77.20")) assertEquals(what, "https://192.168.77.20:8443", offers.get(0).origin().uri().toString());
        }
    }

    @Test public void theAddressIsAlwaysTheSameOne() throws Exception {
        for (var order : List.of(new String[]{"192.168.7.9", "10.0.0.3", "fd00::1"}, new String[]{"fd00::1", "10.0.0.3", "192.168.7.9"}))
            assertEquals("10.0.0.3", offer("a", order).number());
        assertEquals("https://[fd00::1:0:0:9]:8443", offer("a", "fd00::1:0:0:9").origin().uri().toString());
        assertEquals("https://10.0.0.3", Offer.of("a", List.of(InetAddress.getByName("10.0.0.3")), 443,
                Map.of("txtvers", bytes("1"), "ID", bytes(ID), "protovers", bytes("1"))).origin().uri().toString());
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
        ears.heard.says("Synthetic house", offer("Synthetic house", "10.0.0.1"));
        ears.heard.says("Synthetic studio", offer("Synthetic studio", "10.0.0.2"));
        ears.heard.says("synthetic house (2)", offer("synthetic house (2)", "10.0.0.3"));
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

    @Test public void oneDeviceCannotFillThePhone() throws Exception {
        nearby.start();
        for (int i = 0; i < 100; i++) ears.heard.says("n" + i, offer("n" + i, "10.0.0.1"));
        assertEquals(Nearby.MOST, nearby.offers().size());
        ears.heard.says("n0", offer("n0", "10.0.0.9"));
        assertEquals("a known one can still change", "10.0.0.9", nearby.offers().get(0).number());
        assertFalse(nearby.offers().stream().anyMatch(one -> one.service().equals("n99")));
    }
}
