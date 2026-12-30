package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import java.io.ByteArrayOutputStream;
import java.io.Closeable;
import java.io.EOFException;
import java.io.IOException;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.SocketTimeoutException;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Base64;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Callable;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import javax.net.ssl.SSLSocket;
import org.junit.After;
import org.junit.BeforeClass;
import org.junit.ClassRule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

/** The connection to the router against a scripted engine with real TLS. The test thread plays the engine. All values are made up. */
public final class RouterLinkTest {
    private static final int PATIENCE_MS = 20_000;
    private static final String INSTANCE = "EEEEEEEEEEEEEEEEEEEEEA";
    private static final String HELLO = "{'type':'hello','version':1,'engineInstance':'" + INSTANCE + "','connectionId':'RRRRRRRRRRRRRRRRRRRRRA','binding':'direct_tls','maxInFlight':4}";
    private static final String OUTPUT = "{'id':'o1','whole':true,'name':'Synthetic kitchen','volume':1,'health':{'state':'ok'}}";

    @ClassRule public static final TemporaryFolder TEMPORARY = new TemporaryFolder();
    private static PairingPlayer.Identity identity;
    @BeforeClass public static void certificate() throws Exception { identity = new PairingPlayer.Identity(TEMPORARY.getRoot()); }

    private final List<Closeable> open = new ArrayList<>();
    @After public void end() throws IOException { for (int i = open.size() - 1; i >= 0; i--) open.get(i).close(); }

    /** The engine and the app, connected. */
    private final class Pair implements RouterLink.Events {
        final ServerSocket server = new ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"));
        final ExecutorService lane = Executors.newSingleThreadExecutor();
        final LinkedBlockingQueue<String> events = new LinkedBlockingQueue<>();
        final RouterReader reader = new RouterReader();
        volatile long ahead;
        final CompletableFuture<RouterConnection> opening;
        final SSLSocket tls;
        RouterConnection link;

        Pair() throws Exception {
            server.setSoTimeout(PATIENCE_MS);
            var origin = LocalOrigin.parse(URI.create("https://127.0.0.1:" + server.getLocalPort()));
            var opener = new RouterLink.Opener(origin, identity.pin, PairingPlayer.BEARER, () -> {
                try { return PairingPlayer.loopback(); } catch (IOException never) { throw new IllegalStateException(never); }
            }, lane, socket -> true, () -> System.nanoTime() + ahead);
            opening = opener.open(reader, this).link();
            var raw = server.accept();
            raw.setSoTimeout(PATIENCE_MS);
            tls = (SSLSocket) identity.context.getSocketFactory().createSocket(raw, null, server.getLocalPort(), true);
            tls.setUseClientMode(false);
            open.add(() -> { tls.close(); server.close(); lane.shutdown(); });
        }

        /** Answers the upgrade. */
        String upgrade(String extension) throws Exception {
            var head = new StringBuilder();
            while (head.indexOf("\r\n\r\n") < 0) head.append((char) next());
            String key = head.toString().split("Sec-WebSocket-Key: ")[1].split("\r\n")[0];
            tls.getOutputStream().write(("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: "
                    + Base64.getEncoder().encodeToString(MessageDigest.getInstance("SHA-1").digest((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").getBytes(StandardCharsets.US_ASCII)))
                    + "\r\nSec-WebSocket-Protocol: cassist.app.v1\r\n" + extension + "\r\n").getBytes(StandardCharsets.US_ASCII));
            return head.toString();
        }

        Pair connected() throws Exception {
            assertTrue(upgrade("Cassist-Router: 1\r\n").contains("\r\nCassist-Router: 1\r\n"));
            send(HELLO);
            link = opening.get(PATIENCE_MS, TimeUnit.MILLISECONDS);
            assertEquals(INSTANCE, link.instance());
            return this;
        }

        /** Connected, with a watch that is confirmed. */
        Pair watching() throws Exception {
            connected();
            var begun = watch();
            answer(asked("router.watch"), "{'engineInstance':'" + INSTANCE + "','sequence':0,'at':'1','right':'view','changed':{'outputs':[" + OUTPUT + "]}}");
            var reply = begun.get(PATIENCE_MS, TimeUnit.MILLISECONDS);
            assertEquals(RouterLink.Outcome.DONE, reply.outcome());
            assertEquals("view", reply.body().get("right"));
            acknowledged(0, read());
            return this;
        }

        <T> T on(Callable<T> work) throws Exception { return lane.submit(work).get(PATIENCE_MS, TimeUnit.MILLISECONDS); }
        CompletableFuture<RouterLink.Reply> watch() throws Exception { return on(() -> link.watch()); }
        CompletableFuture<RouterLink.Reply> ask(String operation, Map<String, Object> body) throws Exception { return on(() -> link.ask(operation, body)); }
        CompletableFuture<RouterLink.Reply> volume(int percent) throws Exception { return ask("output", Map.of("id", "o1", "percent", percent)); }

        void send(String text) throws IOException {
            byte[] data = text.replace('\'', '"').getBytes(StandardCharsets.UTF_8);
            var frame = new ByteArrayOutputStream();
            frame.write(0x81);
            if (data.length < 126) frame.write(data.length); else { frame.write(126); frame.write(data.length >> 8); frame.write(data.length); }
            frame.write(data);
            tls.getOutputStream().write(frame.toByteArray());
        }

        void event(long sequence, String more) throws IOException {
            send("{'type':'watchEvent','sequence':" + sequence + ",'from':'" + sequence + "','at':'" + (sequence + 1) + "'" + more + "}");
        }

        void volumes(long from, long to) throws IOException {
            for (long i = from; i <= to; i++) event(i, ",'changed':{'outputs':[{'id':'o1','volume':" + (i + 1) + "}]}");
        }

        void answer(Map<String, Object> asked, String body) throws IOException {
            send("{'type':'result','id':" + ((WatchJson.Num) asked.get("id")).token() + ",'body':" + body + "}");
        }

        Map<String, Object> asked(String operation) throws IOException {
            var message = WatchJson.parse(read());
            assertEquals(operation, message.get("op"));
            return message;
        }

        private int next() throws IOException {
            int b = tls.getInputStream().read();
            if (b < 0) throw new EOFException();
            return b;
        }

        /** The next text, or "close", or null when the connection has ended. */
        String read() throws IOException {
            try {
                int flags = next(), length = next() & 127;
                if (length == 126) length = next() * 256 + next();
                int[] mask = {next(), next(), next(), next()};
                var data = new byte[length];
                for (int i = 0; i < length; i++) data[i] = (byte) (next() ^ mask[i % 4]);
                return (flags & 15) == 8 ? "close" : new String(data, StandardCharsets.UTF_8);
            } catch (SocketTimeoutException silent) { throw new AssertionError("Nothing came", silent);
            } catch (IOException ended) { return null; }
        }

        void expect(String... all) throws InterruptedException { for (String one : all) assertEquals(one, events.poll(PATIENCE_MS, TimeUnit.MILLISECONDS)); }
        void quiet() throws Exception { on(() -> null); assertNull(events.poll()); }
        WatchJson.Num shown() { return (WatchJson.Num) reader.list(RouterReader.Kind.OUTPUTS).get("o1").get("volume"); }

        @Override public void changed() { events.add("changed " + shown().token()); }
        @Override public void again() { events.add("again"); }
        @Override public void watchEnded(String code) { events.add("ended " + code); }
        @Override public void lost(boolean malformed) { events.add(malformed ? "malformed" : "lost"); }
    }

    private static RouterLink.Outcome outcome(CompletableFuture<RouterLink.Reply> asked) throws Exception { return asked.get(PATIENCE_MS, TimeUnit.MILLISECONDS).outcome(); }

    private static void acknowledged(int sequence, String raw) { assertTrue(raw, raw.matches("\\{\"type\":\"watchAck\",\"sequence\":" + sequence + ",\"sentMs\":[0-9]{1,6}}")); }

    @Test public void oneConfirmationForUpToFourMessages() throws Exception {
        var pair = new Pair().watching();
        pair.volumes(1, 4);
        acknowledged(4, pair.read());
        long since = System.nanoTime();
        pair.volumes(5, 6);
        acknowledged(6, pair.read());
        assertTrue("it waits for more", System.nanoTime() - since > TimeUnit.MILLISECONDS.toNanos(800));
        pair.expect("changed 2", "changed 3", "changed 4", "changed 5", "changed 6", "changed 7");
        pair.quiet();
    }

    @Test public void aRequestConfirmsToo() throws Exception {
        var pair = new Pair().watching();
        pair.volumes(1, 1);
        pair.expect("changed 2");
        var asked = pair.volume(40);
        var request = pair.asked("router.output");
        assertEquals(new WatchJson.Num("1"), request.get("seen"));
        assertTrue("since the greeting", Long.parseLong(((WatchJson.Num) request.get("sentMs")).token()) < 60_000);
        assertEquals(Map.of("id", "o1", "percent", new WatchJson.Num("40")), request.get("body"));
        pair.answer(request, "{}");
        assertEquals(RouterLink.Outcome.DONE, outcome(asked));
        // Nothing is left to confirm, so the next message of the app is the next request, without `seen`.
        Thread.sleep(1200);
        pair.volume(41);
        assertFalse(pair.asked("router.output").containsKey("seen"));
    }

    @Test public void aMessageThatDoesNotFitBeginsTheWatchAgain() throws Exception {
        var pair = new Pair().watching();
        pair.volumes(1, 1);
        pair.event(3, ""); // The second one is missing.
        pair.event(4, "");
        pair.expect("changed 2", "again");
        pair.quiet();
        assertEquals("2", pair.shown().token());
        var begun = pair.watch();
        var request = pair.asked("router.watch");
        assertEquals(Map.of("at", "2", "engineInstance", INSTANCE), request.get("body"));
        pair.event(5, ""); // Still of the old watch.
        pair.send("{'type':'watchEnd','code':'resync_required'}");
        pair.answer(request, "{'engineInstance':'" + INSTANCE + "','sequence':0,'from':'2','at':'9','resumed':true,'right':'view','changed':{'outputs':[{'id':'o1','volume':9}]}}");
        assertEquals(RouterLink.Outcome.DONE, outcome(begun));
        assertEquals("9", pair.shown().token());
        pair.send("{'type':'watchEvent','sequence':1,'from':'9','at':'10'}");
        pair.expect("changed 9");
        pair.quiet();
    }

    @Test public void faultsOfTheEngineEndTheConnection() throws Exception {
        for (String fault : List.of("{'type':'watchEvent','sequence':10,'from':'1','at':'11'}", "{'type':'result','id':4294967295,'body':{}}", "{'type':'later'}", "no JSON")) {
            var pair = new Pair().watching();
            var asked = pair.volume(40);
            pair.asked("router.output");
            pair.send(fault);
            pair.expect("malformed");
            assertEquals(fault, RouterLink.Outcome.UNKNOWN, outcome(asked));
            assertEquals(RouterLink.Outcome.NOT_SENT, outcome(pair.volume(41)));
            assertNull(pair.read());
            pair.quiet();
        }
        var pair = new Pair().connected();
        pair.event(1, ""); // Nobody asked for a watch.
        pair.expect("malformed");
        pair = new Pair().connected();
        var begun = pair.watch();
        pair.answer(pair.asked("router.watch"), "{'engineInstance':'XXXXXXXXXXXXXXXXXXXXXA','sequence':0,'at':'1'}");
        pair.expect("malformed");
        assertEquals(RouterLink.Outcome.UNKNOWN, outcome(begun));
    }

    @Test public void aStopHasAPlaceOfItsOwn() throws Exception {
        var pair = new Pair().connected();
        var asked = new ArrayList<CompletableFuture<RouterLink.Reply>>();
        for (int i = 0; i < 4; i++) asked.add(pair.volume(i));
        var fifth = pair.volume(5).getNow(null);
        assertEquals("rate_limited", fifth.refusal().code());
        assertFalse(fifth.refusal().uncertain());
        var stop = pair.ask("transport", Map.of("action", "stop", "output", "o1"));
        assertEquals("rate_limited", pair.ask("transport", Map.of("action", "stop", "output", "o1")).getNow(null).refusal().code());
        var requests = new ArrayList<Map<String, Object>>();
        for (int i = 0; i < 4; i++) requests.add(pair.asked("router.output"));
        pair.answer(pair.asked("router.transport"), "{'changed':false}");
        assertEquals(false, stop.get(PATIENCE_MS, TimeUnit.MILLISECONDS).body().get("changed"));
        for (int i = 3; i >= 0; i--) { // In any order.
            pair.answer(requests.get(i), "{}");
            assertEquals(RouterLink.Outcome.DONE, outcome(asked.get(i)));
        }
    }

    @Test public void aQuestionAboutAStopLeavesThePlaceOfAStop() throws Exception {
        var pair = new Pair().connected();
        for (int i = 0; i < 4; i++) pair.volume(i);
        var question = Map.<String, Object>of("action", "stop", "output", "o1", "requestId", "r1", "engineInstance", INSTANCE, "ageMs", 6000L, "ask", true);
        var refused = pair.ask("transport", question).getNow(null);
        assertNotNull("nothing is sent", refused);
        assertEquals("rate_limited", refused.refusal().code());
        var stop = pair.ask("transport", Map.of("action", "stop", "output", "o1", "requestId", "r2", "engineInstance", INSTANCE, "ageMs", 0L));
        for (int i = 0; i < 4; i++) pair.asked("router.output");
        pair.answer(pair.asked("router.transport"), "{}");
        assertEquals(RouterLink.Outcome.DONE, outcome(stop));
    }

    @Test public void notMoreMessagesThanTheEngineTakes() throws Exception {
        var pair = new Pair().connected();
        for (int i = 0; i < 16; i++) {
            var asked = pair.volume(i);
            pair.answer(pair.asked("router.output"), "{}");
            assertEquals(RouterLink.Outcome.DONE, outcome(asked));
        }
        assertEquals("rate_limited", pair.volume(17).getNow(null).refusal().code());
        var stop = pair.ask("transport", Map.of("action", "stop", "input", "i1"));
        pair.answer(pair.asked("router.transport"), "{}");
        assertEquals(RouterLink.Outcome.DONE, outcome(stop));
        assertEquals("rate_limited", pair.volume(17).getNow(null).refusal().code()); // The stop counts too.
        pair.ahead += TimeUnit.SECONDS.toNanos(1);
        pair.volume(18);
        pair.asked("router.output");
    }

    @Test public void aRefusalIsPassedOn() throws Exception {
        var pair = new Pair().connected();
        var asked = pair.volume(40);
        String id = ((WatchJson.Num) pair.asked("router.output").get("id")).token();
        pair.send("{'type':'error','id':" + id + ",'error':{'code':'output_unavailable','message':'x','next':'y','id':'o1'}}");
        var reply = asked.get(PATIENCE_MS, TimeUnit.MILLISECONDS);
        assertEquals(new RouterWire.Refusal("output_unavailable", -1, null, "o1", 0), reply.refusal());
        assertEquals("Reply REFUSED", reply.toString());
        var body = new HashMap<String, Object>();
        body.put("name", "x".repeat(9000));
        assertEquals(RouterLink.Outcome.NOT_SENT, outcome(pair.ask("apply", body)));
        var begun = pair.watch();
        id = ((WatchJson.Num) pair.asked("router.watch").get("id")).token(); // The long one never left.
        pair.send("{'type':'error','id':" + id + ",'error':{'code':'unavailable','message':'x','next':'y','retryAfterMs':900}}");
        assertEquals(900, begun.get(PATIENCE_MS, TimeUnit.MILLISECONDS).refusal().retryAfterMs());
        pair.quiet();
    }

    @Test public void anAnswerThatComesTooLateCountsNoMore() throws Exception {
        var pair = new Pair().connected();
        var asked = pair.volume(40);
        var request = pair.asked("router.output");
        pair.ahead += TimeUnit.SECONDS.toNanos(6); // The phone slept.
        pair.answer(request, "{}");
        assertEquals(RouterLink.Outcome.UNKNOWN, outcome(asked));
        pair.answer(request, "{}"); // Once more: nobody waits for it, and it is no fault.
        pair.quiet();
        var begun = pair.watch();
        request = pair.asked("router.watch");
        pair.ahead += TimeUnit.SECONDS.toNanos(6);
        pair.answer(request, "{'engineInstance':'" + INSTANCE + "','sequence':0,'at':'1'}");
        pair.expect("lost"); // Otherwise a watch would run that nobody knows of.
        assertEquals(RouterLink.Outcome.UNKNOWN, outcome(begun));
    }

    @Test public void endlessLateAnswersAreAFault() throws Exception {
        var pair = new Pair().connected();
        pair.volume(40);
        var request = pair.asked("router.output");
        for (int i = 0; i < 65; i++) pair.answer(request, "{}");
        pair.quiet();
        pair.answer(request, "{}");
        pair.expect("malformed");
    }

    @Test public void theEndOfAWatchAndOfTheConnection() throws Exception {
        var pair = new Pair().watching();
        pair.send("{'type':'watchEnd','code':'resync_required'}");
        pair.expect("ended resync_required");
        var asked = pair.volume(40);
        pair.asked("router.output");
        var closing = pair.on(() -> pair.link.close());
        assertEquals("close", pair.read());
        assertFalse(closing.isDone());
        pair.tls.close();
        closing.get(PATIENCE_MS, TimeUnit.MILLISECONDS);
        assertEquals(RouterLink.Outcome.UNKNOWN, outcome(asked));
        pair.quiet(); // Nobody is told about an end that he asked for.
        var other = new Pair().watching();
        other.tls.close();
        other.expect("lost");
    }

    @Test public void anEngineWithoutTheRouterNeedsAnUpdate() throws Exception {
        for (String extension : List.of("", "Cassist-Local-Player: 1\r\n", "Cassist-Router: 2\r\n")) {
            var pair = new Pair();
            pair.upgrade(extension);
            try {
                pair.opening.get(PATIENCE_MS, TimeUnit.MILLISECONDS);
                throw new AssertionError("It is connected");
            } catch (ExecutionException failed) {
                assertEquals(Player.Refusal.UPDATE_NEEDED, ((Player.NotConnected) failed.getCause()).refusal);
            }
        }
    }
}
