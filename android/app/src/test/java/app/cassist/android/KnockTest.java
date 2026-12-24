package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotEquals;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Knock.Answer;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.Random;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import javax.net.SocketFactory;
import javax.net.ssl.SSLSocket;
import org.junit.BeforeClass;
import org.junit.ClassRule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

/** Which address of a chosen Cassist is shown. The network of the shared examples is FED IN; the handshake has a real one, on loopback. */
public final class KnockTest {
    @ClassRule public static final TemporaryFolder TEMPORARY = new TemporaryFolder();
    private static PairingPlayer.Identity identity, old;

    @BeforeClass public static void certificates() throws Exception {
        identity = new PairingPlayer.Identity(TEMPORARY.newFolder());
        old = new PairingPlayer.Identity(TEMPORARY.newFolder(), "-30d");
    }

    private final ArrayDeque<Runnable> workers = new ArrayDeque<>();
    private final List<Knock.Ended> ended = new ArrayList<>();
    private final List<DirectLocalSession.Binding> used = new ArrayList<>();
    private final Map<String, Answer> network = new HashMap<>();
    private final Knock knock = new Knock((place, id, way) -> {
        used.add(way);
        return network.getOrDefault(place.authority(), Answer.NONE);
    }, workers::add, Runnable::run, new Random(1));

    private static LocalOrigin place(String text) { return LocalOrigin.parse(URI.create("https://" + text)); }

    /** As {@link NearbyNetwork} does it, with these networks. */
    private static Nearby.Ways ways(List<Subnet> subnets) {
        return places -> {
            var result = new LinkedHashMap<LocalOrigin, DirectLocalSession.Binding>();
            for (var one : places)
                if (subnets.stream().anyMatch(net -> net.holds(one.literal()))) result.put(one, DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), one.literal()));
            return result;
        };
    }

    @Test public void theSharedExamples() throws Exception {
        var shared = WatchJson.parse(new String(Files.readAllBytes(Paths.get("../../api/app-wire/found-address.examples.json")), StandardCharsets.UTF_8));
        var examples = WatchJson.list(shared.get("examples"), 100);
        assertTrue(examples.size() >= 13);
        for (Object one : examples) {
            var example = WatchJson.obj(one);
            String what = (String) example.get("name");
            var expected = WatchJson.obj(example.get("expected"));
            network.clear();
            used.clear();
            ended.clear();
            Object announced = WatchJson.obj(WatchJson.list(example.get("announcements"), 1000).get(0)).get("id");
            for (Object there : WatchJson.list(example.get("network"), 100)) {
                var host = WatchJson.obj(there);
                String address = (String) host.get("address");
                boolean right = "handshake".equals(host.get("answers")) && announced.equals(host.get("key")) && address.startsWith(host.get("certificateFor") + ":");
                network.put(address, !right ? Answer.NONE : Boolean.FALSE.equals(host.get("datesFit")) ? Answer.DATES : Answer.PASSED);
            }
            var subnets = new ArrayList<Subnet>();
            for (Object net : WatchJson.list(example.get("subnets"), 10)) {
                String[] parts = ((String) net).split("/");
                subnets.add(new Subnet(InetAddress.getByName(parts[0].replaceAll("\\.0$", ".250")), Integer.parseInt(parts[1])));
            }
            var places = new LinkedHashSet<LocalOrigin>();
            for (Object said : WatchJson.list(example.get("announcements"), 1000)) {
                var announcement = WatchJson.obj(said);
                var addresses = new ArrayList<InetAddress>();
                for (Object address : WatchJson.list(announcement.get("addresses"), 100)) addresses.add(InetAddress.getByName((String) address));
                var offer = Offer.of("a", addresses, Integer.parseInt(((WatchJson.Num) announcement.get("port")).token()), Map.of("txtvers", new byte[]{'1'}, "protovers", new byte[]{'1'},
                        "id", ("A".repeat(42) + "E").getBytes(StandardCharsets.UTF_8)));
                if (offer != null) places.addAll(offer.at());
            }
            knock.start("id", places, ways(subnets), ended::add);
            int most = 0;
            while (!workers.isEmpty()) {
                most = Math.max(most, workers.size());
                workers.remove().run();
            }
            assertEquals(what, 1, ended.size());
            Object shown = expected.get("shown");
            assertEquals(what, shown, ended.get(0).place() == null ? null : ended.get(0).place().authority());
            String says = String.valueOf(expected.get("says"));
            if (shown == null) assertEquals(what, says.contains("date") ? Answer.DATES : says.contains("may try") ? Answer.NOWHERE : Answer.NONE, ended.get(0).answer());
            assertTrue(what, used.size() <= Knock.MOST && most <= Knock.AT_ONCE);
            if (expected.containsKey("connections")) assertEquals(what, expected.get("connections"), new WatchJson.Num("" + used.size()));
        }
    }

    @Test public void chanceDecidesWhichOfManyAreTried() {
        var places = new ArrayList<LocalOrigin>();
        for (int i = 0; i < 40; i++) places.add(place("192.168.77." + (100 + i) + ":8443"));
        knock.start("id", places, ways(List.of(new Subnet(place("192.168.77.250").literal(), 24))), ended::add);
        while (!workers.isEmpty()) workers.remove().run();
        assertTrue(used.stream().anyMatch(way -> (way.address().getAddress()[3] & 255) > 107));
    }

    @Test public void theFirstThatPassedEndsTheOthers() {
        network.put("192.168.77.2:8443", Answer.PASSED);
        var places = List.of(place("192.168.77.1:8443"), place("192.168.77.2:8443"), place("192.168.77.3:8443"));
        knock.start("id", places, ways(List.of(new Subnet(place("192.168.77.250").literal(), 24))), ended::add);
        var tasks = List.copyOf(workers);
        assertEquals(3, tasks.size());
        for (var one : tasks) one.run();
        assertEquals(1, ended.size());
        assertEquals(place("192.168.77.2:8443").uri(), ended.get(0).place().uri());
        assertTrue(used.stream().noneMatch(DirectLocalSession.Binding::valid));
    }

    @Test public void afterStopNobodyHearsOfIt() {
        network.put("192.168.77.1:8443", Answer.PASSED);
        var ways = ways(List.of(new Subnet(place("192.168.77.250").literal(), 24)));
        knock.start("id", List.of(place("192.168.77.1:8443")), ways, ended::add);
        var late = workers.remove();
        knock.stop();
        late.run();
        assertTrue(ended.isEmpty());
        assertFalse(used.get(0).valid());
        knock.start("id", List.of(place("192.168.77.1:8443")), ways, ended::add);
        late = workers.remove();
        knock.start("other", List.of(), ways, ended::add);
        late.run();
        assertEquals("of the second choice only", 1, ended.size());
        assertEquals(Answer.NOWHERE, ended.get(0).answer());
    }

    @Test public void onlyItsOwnNetworksCount() throws Exception {
        var home = new Subnet(InetAddress.getByName("192.168.77.250"), 24);
        assertTrue(home.holds(InetAddress.getByName("192.168.77.1")));
        assertFalse(home.holds(InetAddress.getByName("192.168.78.1")));
        assertFalse("itself", home.holds(home.own()));
        assertFalse(home.holds(InetAddress.getByName("fd00::1")));
        assertTrue(new Subnet(InetAddress.getByName("10.1.0.9"), 15).holds(InetAddress.getByName("10.0.255.9")));
        assertFalse("everything is no network", new Subnet(home.own(), 0).holds(InetAddress.getByName("192.168.77.1")));
        assertTrue(new Subnet(InetAddress.getByName("fd00:1::9"), 64).holds(InetAddress.getByName("fd00:1::7")));
    }

    // The handshake

    /** What a peer hears after the handshake, or null if there was none. */
    private static CompletableFuture<Integer> serve(ServerSocket server, PairingPlayer.Identity who) {
        var heard = new CompletableFuture<Integer>();
        var thread = new Thread(() -> {
            try (var raw = server.accept()) {
                raw.setSoTimeout(PairingPlayer.PATIENCE_MS);
                if (who == null) { heard.complete(raw.getInputStream().readAllBytes().length); return; }
                var tls = (SSLSocket) who.context.getSocketFactory().createSocket(raw, null, server.getLocalPort(), true);
                tls.setUseClientMode(false);
                tls.startHandshake();
                heard.complete(tls.getInputStream().readAllBytes().length);
            } catch (Exception ended) { heard.complete(null); }
        });
        thread.setDaemon(true);
        thread.start();
        return heard;
    }

    private static Answer at(ServerSocket server, String id) {
        return new KnockTls().at(place("127.0.0.1:" + server.getLocalPort()), id, DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), InetAddress.getLoopbackAddress()));
    }

    @Test public void theHandshakeProvesTheKeyAndSendsNothingElse() throws Exception {
        try (var server = new ServerSocket(0, 4, InetAddress.getLoopbackAddress())) {
            var heard = serve(server, identity);
            assertEquals(Answer.PASSED, at(server, identity.pin));
            assertEquals("bytes after the handshake", Integer.valueOf(0), heard.get(PairingPlayer.PATIENCE_MS, TimeUnit.MILLISECONDS));
            serve(server, identity);
            assertEquals("another key", Answer.NONE, at(server, old.pin));
        }
    }

    @Test public void wrongDatesAreToldOnlyForTheRightKey() throws Exception {
        try (var server = new ServerSocket(0, 4, InetAddress.getLoopbackAddress())) {
            var heard = serve(server, old);
            assertEquals(Answer.DATES, at(server, old.pin));
            assertNotEquals("nothing after the handshake", Boolean.TRUE, Optional.ofNullable(heard.get(PairingPlayer.PATIENCE_MS, TimeUnit.MILLISECONDS)).map(bytes -> bytes > 0).orElse(false));
            serve(server, old);
            assertEquals(Answer.NONE, at(server, identity.pin));
        }
    }

    @Test public void aSilentPeerIsLeftWhenThePersonLeaves() throws Exception {
        try (var server = new ServerSocket(0, 4, InetAddress.getLoopbackAddress())) {
            var heard = serve(server, null);
            var way = DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), InetAddress.getLoopbackAddress());
            var answer = CompletableFuture.supplyAsync(() -> new KnockTls().at(place("127.0.0.1:" + server.getLocalPort()), identity.pin, way));
            Thread.sleep(300);
            long left = System.nanoTime();
            way.invalidate();
            assertEquals(Answer.NONE, answer.get(PairingPlayer.PATIENCE_MS, TimeUnit.MILLISECONDS));
            assertTrue(System.nanoTime() - left < TimeUnit.SECONDS.toNanos(3));
            assertTrue("only the first message of the handshake", heard.get(PairingPlayer.PATIENCE_MS, TimeUnit.MILLISECONDS) > 0);
        }
    }

    @Test public void nobodyThere() throws Exception {
        int closed;
        try (var probe = new ServerSocket(0)) { closed = probe.getLocalPort(); }
        assertEquals(Answer.NONE, new KnockTls().at(place("127.0.0.1:" + closed), identity.pin,
                DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), InetAddress.getLoopbackAddress())));
    }
}
