package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

import app.cassist.android.Player.Kind;
import app.cassist.android.Player.Refusal;
import java.io.ByteArrayOutputStream;
import java.io.Closeable;
import java.io.EOFException;
import java.io.File;
import java.io.FileInputStream;
import java.io.FilterOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.SocketException;
import java.net.SocketTimeoutException;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Base64;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Callable;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import javax.net.SocketFactory;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLSocket;
import org.junit.After;
import org.junit.Before;
import org.junit.BeforeClass;
import org.junit.ClassRule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

/**
 * The real connection against a scripted player with real TLS. The test thread plays the player:
 * it reads each message of the app and writes each answer. All values are made up.
 */
public final class PlayerLinkTest {
    /** Only a fault takes this long. */
    private static final int PATIENCE_MS = 30_000;
    private static final String BEARER = "A".repeat(43);
    private static final String INSTANCE = "EEEEEEEEEEEEEEEEEEEEEA", WATCH = "WWWWWWWWWWWWWWWWWWWWWA", WATCH_2 = "XXXXXXXXXXXXXXXXXXXXXA";
    private static final String ROOT = "RRRRRRRRRRRRRRRRRRRRRA", FOLDER = "FFFFFFFFFFFFFFFFFFFFFA", TRACK = "TTTTTTTTTTTTTTTTTTTTTA",
            CURSOR = "CCCCCCCCCCCCCCCCCCCCCA";
    private static final String HELLO = "{\"type\":\"hello\",\"version\":1,\"engineInstance\":\"" + INSTANCE
            + "\",\"connectionId\":\"" + ROOT + "\",\"binding\":\"direct_tls\",\"maxInFlight\":4}";

    @ClassRule public static final TemporaryFolder TEMPORARY = new TemporaryFolder();
    private static Identity valid, expired, early, elsewhere;

    private final List<Closeable> open = new ArrayList<>();
    private final List<Throwable> uncaught = Collections.synchronizedList(new ArrayList<>());
    private Thread.UncaughtExceptionHandler before;

    // Certificates

    private static final class Identity {
        private static final char[] PASSWORD = "synthetic-test".toCharArray();
        private final File file;
        private final Process keytool;
        SSLContext context;
        String pin;

        Identity(String name, String address, String start, int days) throws IOException {
            file = new File(TEMPORARY.getRoot(), name + ".p12");
            keytool = new ProcessBuilder(System.getProperty("java.home") + "/bin/keytool", "-genkeypair", "-alias", "synthetic",
                    "-dname", "CN=synthetic", "-ext", "SAN=ip:" + address, "-keyalg", "EC", "-groupname", "secp256r1",
                    "-startdate", start, "-validity", "" + days, "-storetype", "PKCS12", "-keystore", file.getPath(),
                    "-storepass", new String(PASSWORD)).redirectErrorStream(true).start();
        }

        Identity read() throws Exception {
            var said = new ByteArrayOutputStream();
            for (int c; (c = keytool.getInputStream().read()) >= 0;) said.write(c);
            assertEquals(said.toString("UTF-8"), 0, keytool.waitFor());
            var keys = KeyStore.getInstance("PKCS12");
            try (InputStream input = new FileInputStream(file)) { keys.load(input, PASSWORD); }
            var manager = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
            manager.init(keys, PASSWORD);
            context = SSLContext.getInstance("TLS");
            context.init(manager.getKeyManagers(), null, null);
            pin = Base64.getUrlEncoder().withoutPadding().encodeToString(MessageDigest.getInstance("SHA-256")
                    .digest(keys.getCertificate("synthetic").getPublicKey().getEncoded()));
            return this;
        }
    }

    @BeforeClass public static void certificates() throws Exception {
        valid = new Identity("valid", "127.0.0.1", "-1d", 30);
        expired = new Identity("expired", "127.0.0.1", "-10d", 1);
        early = new Identity("early", "127.0.0.1", "+10d", 1);
        elsewhere = new Identity("elsewhere", "127.0.0.2", "-1d", 30);
        for (var one : List.of(valid, expired, early, elsewhere)) one.read();
    }

    // The player

    private final class Engine {
        final ServerSocket server = new ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"));
        final Identity identity;

        Engine(Identity identity) throws IOException {
            this.identity = identity;
            server.setSoTimeout(PATIENCE_MS);
            open.add(server);
        }

        Socket accept() throws IOException {
            var raw = server.accept();
            raw.setSoTimeout(PATIENCE_MS);
            open.add(raw);
            return raw;
        }

        Peer handshake() throws IOException {
            var tls = (SSLSocket) identity.context.getSocketFactory().createSocket(accept(), null, server.getLocalPort(), true);
            tls.setUseClientMode(false);
            open.add(tls);
            tls.startHandshake();
            return new Peer(tls);
        }

        /** Up to the message before the first request. */
        Peer connect(Client client) throws Exception {
            client.open();
            var peer = handshake();
            peer.upgrade();
            peer.send(HELLO);
            client.connected();
            return peer;
        }
    }

    private record Asked(long id, String operation, long timeoutMs, String body) { }

    /** The player's end of one connection. */
    private static final class Peer implements Closeable {
        final SSLSocket tls;
        private final InputStream in;
        private final OutputStream out;

        Peer(SSLSocket tls) throws IOException { this.tls = tls; in = tls.getInputStream(); out = tls.getOutputStream(); }

        String request() throws IOException {
            var head = new StringBuilder();
            while (head.indexOf("\r\n\r\n") < 0) head.append((char) next());
            return head.toString();
        }

        static String key(String request) {
            int at = request.indexOf("Sec-WebSocket-Key: ") + 19;
            return request.substring(at, request.indexOf("\r\n", at));
        }

        static String accepted(String request) throws Exception {
            return "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: "
                    + Base64.getEncoder().encodeToString(MessageDigest.getInstance("SHA-1").digest(
                            (key(request) + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").getBytes(StandardCharsets.US_ASCII)))
                    + "\r\nSec-WebSocket-Protocol: cassist.app.v1\r\nCassist-Local-Player: 1\r\n\r\n";
        }

        void upgrade() throws Exception { write(accepted(request())); }

        void write(String bytes) throws IOException { write(bytes.getBytes(StandardCharsets.UTF_8)); }
        void write(byte[] bytes) throws IOException { out.write(bytes); out.flush(); }

        void send(String text) throws IOException { frame(0x81, text.getBytes(StandardCharsets.UTF_8)); }

        void frame(int flags, byte[] data) throws IOException {
            var frame = new ByteArrayOutputStream();
            frame.write(flags);
            if (data.length < 126) frame.write(data.length);
            else if (data.length < 65536) { frame.write(126); frame.write(data.length >> 8); frame.write(data.length); }
            else { frame.write(127); for (int i = 7; i >= 0; i--) frame.write((int) ((long) data.length >> 8 * i)); }
            frame.write(data);
            write(frame.toByteArray());
        }

        private int next() throws IOException {
            int b = in.read();
            if (b < 0) throw new EOFException();
            return b;
        }

        /** The next text, or "pong", or "close" with its code; null when the connection has ended. */
        String read() throws IOException {
            try {
                int flags = next(), marker = next();
                assertTrue("a whole masked frame", (flags & 0xf0) == 0x80 && (marker & 0x80) != 0);
                int length = marker & 127;
                assertTrue(length < 127);
                if (length == 126) length = next() * 256 + next();
                var mask = new int[]{next(), next(), next(), next()};
                var data = new byte[length];
                for (int i = 0; i < length; i++) data[i] = (byte) (next() ^ mask[i % 4]);
                return switch (flags & 15) {
                    case 1 -> new String(data, StandardCharsets.UTF_8);
                    case 8 -> "close " + ((data[0] & 255) * 256 + (data[1] & 255));
                    case 10 -> "pong";
                    default -> throw new AssertionError("Unexpected frame");
                };
            } catch (SocketTimeoutException silent) { throw new AssertionError("Nothing came", silent);
            } catch (IOException ended) { return null; }
        }

        /** All that still comes, until the connection ends. */
        List<String> rest() throws IOException {
            var all = new ArrayList<String>();
            for (String one; (one = read()) != null;) all.add(one);
            return all;
        }

        Asked asked(String operation) throws IOException {
            String raw = read();
            assertTrue("a request instead of " + raw, raw != null && raw.startsWith("{\"type\":\"request\","));
            var request = WatchJson.parse(raw);
            WatchJson.fields(request, "type", "id", "op", "timeoutMs", "body");
            assertEquals(operation, request.get("op"));
            return new Asked(WatchJson.number(request.get("id"), 1, 0xffff_ffffL), operation,
                    WatchJson.number(request.get("timeoutMs"), 1, 5000), PlayerWireTest.text(request.get("body")));
        }

        Asked command(String body) throws IOException {
            var asked = asked(PlayerWire.COMMAND);
            assertEquals(body, asked.body());
            return asked;
        }

        void result(Asked asked, String body) throws IOException { send("{\"type\":\"result\",\"id\":" + asked.id() + ",\"body\":" + body + "}"); }
        void accept(Asked asked) throws IOException { result(asked, "{\"outcome\":\"accepted\"}"); }

        void error(Asked asked, String code, long retryAfterMs) throws IOException {
            send("{\"type\":\"error\",\"id\":" + asked.id() + ",\"code\":\"" + code + "\""
                    + (retryAfterMs > 0 ? ",\"retryAfterMs\":" + retryAfterMs : "") + "}");
        }

        void event(String watch, long sequence, long track) throws IOException {
            send("{\"type\":\"watchEvent\",\"watchId\":\"" + watch + "\",\"sequence\":" + sequence + ",\"snapshot\":" + playing(track) + "}");
        }

        void end(String watch, String code) throws IOException {
            send("{\"type\":\"watchEnd\",\"watchId\":\"" + watch + "\",\"code\":\"" + code + "\"}");
        }

        void ack(String watch, long sequence) throws IOException {
            assertEquals("{\"type\":\"watchAck\",\"watchId\":\"" + watch + "\",\"sequence\":" + sequence + "}", read());
        }

        void watching(Client client, String watch, long track) throws Exception {
            client.watch();
            started(watch, track);
            client.expect("watch: track " + track);
            ack(watch, 0);
        }

        void started(String watch, long track) throws IOException {
            var asked = asked(PlayerWire.WATCH);
            assertEquals("{}", asked.body());
            result(asked, "{\"watchId\":\"" + watch + "\",\"sequence\":0,\"snapshot\":" + playing(track) + "}");
        }

        @Override public void close() throws IOException { tls.close(); }
    }

    /** The number of the track tells the snapshots apart. */
    private static String playing(long track) {
        return "{\"state\":\"playing\",\"controlAllowed\":true,\"track\":{\"trackInstance\":" + track
                + ",\"title\":\"Synthetic tone\",\"positionMs\":0,\"sampleAgeMs\":0,\"durationMs\":null},"
                + "\"queue\":null,\"skipped\":null,\"error\":null}";
    }

    // The app

    private final class Client implements Player.Events, Closeable {
        volatile Thread laneThread;
        final ThreadPoolExecutor lane = new ThreadPoolExecutor(1, 1, 0, TimeUnit.SECONDS, new LinkedBlockingQueue<>(),
                task -> laneThread = new Thread(task, "Test lane"));
        final int port;
        final String pin;
        /** What happened, in the order in which the lane saw it. */
        final LinkedBlockingQueue<String> events = new LinkedBlockingQueue<>();
        DirectLocalSession.Binding binding;
        boolean noticesSilence = true;
        Runnable inSnapshot = () -> { };
        CompletableFuture<Player.Link> opening;
        Player.Link link;

        Client(Engine engine) throws IOException { this(engine.server.getLocalPort(), engine.identity.pin, SocketFactory.getDefault()); }

        Client(int port, String pin, SocketFactory network) throws IOException {
            this.port = port;
            this.pin = pin;
            binding = DirectLocalSession.Binding.revocable(network, InetAddress.getByName("127.0.0.1"));
            open.add(this);
        }

        <T> T on(Callable<T> work) throws Exception { return lane.submit(work).get(PATIENCE_MS, TimeUnit.MILLISECONDS); }

        void open() throws Exception {
            var opener = new PlayerLink.Opener(LocalOrigin.parse(URI.create("https://127.0.0.1:" + port)), pin, BEARER,
                    () -> binding, lane, socket -> {
                        assertTrue("connected, and before TLS", socket.isConnected() && !(socket instanceof SSLSocket));
                        return noticesSilence;
                    });
            opening = on(() -> opener.open(this));
        }

        void connected() throws Exception {
            link = opening.get(PATIENCE_MS, TimeUnit.MILLISECONDS);
            assertEquals(INSTANCE, link.instance());
        }

        void refused(Refusal refusal, long retryAfterMs) throws Exception {
            try {
                opening.get(PATIENCE_MS, TimeUnit.MILLISECONDS);
                fail("It is connected");
            } catch (ExecutionException failed) {
                var why = (Player.NotConnected) failed.getCause();
                assertEquals(refusal, why.refusal);
                assertEquals(retryAfterMs, why.retryAfterMs);
            }
        }

        private void note(String event) {
            events.add(Thread.currentThread() == laneThread ? event : event + " on a wrong thread");
        }

        /** Notes the outcome of a call that this makes on the lane. */
        private <T> void call(String name, Callable<CompletableFuture<T>> call) throws Exception {
            on(() -> call.call().whenComplete((value, failure) -> note(name + ": " + text(value, failure))));
        }

        private String text(Object value, Throwable failure) {
            if (failure instanceof Player.RequestFailed failed)
                return failed.code + (failed.retryAfterMs > 0 ? " " + failed.retryAfterMs : "");
            if (failure != null) return failure.toString();
            if (value instanceof Player.Reply reply) return reply.outcome() + (reply.code() == null ? "" : " " + reply.code());
            if (value instanceof Player.Snapshot snapshot) return "track " + snapshot.track().instance();
            if (value instanceof Player.Page page) return page.items().size() + " items" + (page.nextCursor() == null ? "" : " and more");
            return "done";
        }

        void watch() throws Exception { call("watch", () -> link.watch()); }
        void browse(String id, String cursor) throws Exception { call("browse", () -> link.browse(id, cursor)); }
        void send(Player.Command command) throws Exception { call(command.kind().toString(), () -> link.command(command)); }
        void send(Kind kind) throws Exception { send(Player.Command.of(kind)); }
        void end() throws Exception { call("close", () -> link.close()); }

        void expect(String... expected) throws InterruptedException {
            for (String one : expected) assertEquals(one, events.poll(PATIENCE_MS, TimeUnit.MILLISECONDS));
        }

        /** Nothing more happened. The lane has done all that it had to do. */
        void quiet() throws Exception {
            on(() -> null);
            assertEquals(null, events.poll());
        }

        @Override public void snapshot(Player.Snapshot snapshot) {
            note("track " + snapshot.track().instance());
            inSnapshot.run();
        }
        @Override public void watchEnded(String code) { note("ended " + code); }
        @Override public void lost() { note("lost"); }

        @Override public void close() throws IOException {
            if (binding != null) binding.invalidate();
            lane.shutdown();
        }
    }

    // What must hold after every test

    @Before public void noteWhatNobodyCatches() {
        before = Thread.getDefaultUncaughtExceptionHandler();
        Thread.setDefaultUncaughtExceptionHandler((thread, failure) -> uncaught.add(failure));
    }

    @After public void nothingStaysBehind() throws Exception {
        try {
            for (int i = open.size() - 1; i >= 0; i--) try { open.get(i).close(); } catch (IOException gone) { /* Good. */ }
            long due = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(PATIENCE_MS);
            while (!left().isEmpty() && System.nanoTime() - due < 0) Thread.sleep(5);
            assertEquals(List.of(), left());
            assertEquals("on Android this would end the app", List.of(), uncaught);
        } finally { Thread.setDefaultUncaughtExceptionHandler(before); }
    }

    /** Threads and timers of the connection. The two timer threads serve all connections and stay. */
    private static List<String> left() throws ReflectiveOperationException {
        var left = new ArrayList<String>();
        for (var thread : Thread.getAllStackTraces().keySet())
            if (thread.isAlive() && (thread.getName().equals("Cassist player") || thread.getName().equals("Cassist player writer")))
                left.add(thread.getName());
        for (Class<?> owner : List.of(PlayerLink.class, WatchSocket.class)) {
            var field = owner.getDeclaredField("TIMERS");
            field.setAccessible(true);
            int waiting = ((ScheduledThreadPoolExecutor) field.get(null)).getQueue().size();
            if (waiting > 0) left.add(waiting + " timers of " + owner.getSimpleName());
        }
        return left;
    }

    // 1. Open and watch

    @Test public void opensAndWatches() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        client.open();
        var peer = engine.handshake();
        String request = peer.request();
        assertEquals("GET /v1/app HTTP/1.1\r\nHost: 127.0.0.1:" + client.port + "\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                + "Sec-WebSocket-Key: " + Peer.key(request) + "\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: cassist.app.v1\r\n"
                + "Cassist-Local-Player: 1\r\nAuthorization: Bearer " + BEARER + "\r\n\r\n", request);
        assertEquals(16, Base64.getDecoder().decode(Peer.key(request)).length);
        peer.write(Peer.accepted(request));
        peer.send(HELLO);
        client.connected();
        peer.watching(client, WATCH, 1);
        for (int i = 1; i <= 5; i++) {
            peer.event(WATCH, i, 10 + i);
            client.expect("track " + (10 + i));
            peer.ack(WATCH, i);
        }
        client.quiet();
    }

    @Test public void acknowledgesAfterTheCallback() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        // What the callback sends is on its way before the acknowledgement.
        client.inSnapshot = () -> client.link.command(Player.Command.of(Kind.STOP));
        peer.event(WATCH, 1, 2);
        peer.command("{\"kind\":\"stop\"}");
        peer.ack(WATCH, 1);
    }

    @Test public void aFailingCallbackEndsTheLinkWithoutAnAcknowledgement() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        client.inSnapshot = () -> { throw new IllegalStateException("synthetic"); };
        peer.event(WATCH, 1, 2);
        client.expect("track 2", "lost");
        assertEquals(List.of(), peer.rest());
    }

    // 2. Refusals

    private static Map<String, Object> refusals() throws IOException {
        return WatchJson.parse(new String(Files.readAllBytes(
                Paths.get("../../custom_components/cassist/tests/upgrade_denial.json")), StandardCharsets.UTF_8));
    }

    private static String changed(Object text, String from, String to) {
        assertTrue(from, ((String) text).contains(from));
        return ((String) text).replace(from, to);
    }

    /** The answer to an upgrade, and what the app makes of it. */
    private void answer(Engine engine, String response, Refusal refusal, long retryAfterMs) throws Exception {
        var client = new Client(engine);
        client.open();
        try (var peer = engine.handshake()) {
            peer.request();
            peer.write(response);
            peer.tls.shutdownOutput();
            client.refused(refusal, retryAfterMs);
        }
    }

    @Test public void understandsEachRefusal() throws Exception {
        var engine = new Engine(valid);
        var all = refusals();
        answer(engine, (String) all.get("response"), Refusal.UNAUTHORIZED, 0);
        answer(engine, (String) all.get("rate_limited"), Refusal.UNAVAILABLE, 1000);
        answer(engine, (String) all.get("unavailable"), Refusal.UNAVAILABLE, 1000);
        answer(engine, changed(all.get("unavailable"), "Retry-After: 1", "Retry-After: 86400"), Refusal.UNAVAILABLE, 86_400_000);
        // Names of headers have no case.
        answer(engine, changed(all.get("rate_limited"), "Retry-After", "retry-after"), Refusal.UNAVAILABLE, 1000);
    }

    @Test public void aRefusalOutsideTheContractNeedsAnUpdate() throws Exception {
        var engine = new Engine(valid);
        var all = refusals();
        for (String[] change : new String[][]{{"Connection: close", "Connection: keep-alive"}, {"no-store", "no-cache"},
                {"application/problem+json", "application/json"}, {"Content-Length: 69", "Content-Length: 68"},
                {"Content-Length: 69", "Content-Length: 1025"}, {"Content-Length: 69", "Content-Length: +69"},
                {"Retry-After: 1\r\n", ""}, {"Retry-After: 1", "Retry-After: 0"}, {"Retry-After: 1", "Retry-After: 86401"},
                {"Retry-After: 1", "Retry-After: soon"}, {"Retry-After: 1", "Retry-After: 1\r\nRetry-After: 1"},
                {"Retry-After: 1", "Retry-After: 1\r\nServer: synthetic"}, {"\"status\":429", "\"status\":428"},
                {"\"Rate limited\"", "\"Rate Limited\""}, {"/rate_limited", "/rate-limited"}, {" 429 ", " 503 "}, {" 429 ", " 403 "},
                {"HTTP/1.1", "HTTP/1.0"}})
            answer(engine, changed(all.get("rate_limited"), change[0], change[1]), Refusal.UPDATE_NEEDED, 0);
        answer(engine, changed(all.get("response"), "cassist-local", "other"), Refusal.UPDATE_NEEDED, 0);
        answer(engine, changed(all.get("response"), "WWW-Authenticate: Bearer realm=\"cassist-local\"", "Retry-After: 1"), Refusal.UPDATE_NEEDED, 0);
    }

    @Test public void aRefusalThatStopsHalfwayIsALostConnection() throws Exception {
        var engine = new Engine(valid);
        String whole = (String) refusals().get("response");
        for (int length : new int[]{0, 5, 60, whole.length() - 1}) answer(engine, whole.substring(0, length), Refusal.UNAVAILABLE, 0);
    }

    @Test public void onlyOneExactEchoNegotiates() throws Exception {
        var engine = new Engine(valid);
        String echo = "Cassist-Local-Player: 1\r\n";
        for (String[] change : new String[][]{{echo, ""}, {echo, echo + echo}, {echo, echo + "cassist-local-player: 1\r\n"},
                {echo, "Cassist-Local-Player: 2\r\n"}, {echo, "Cassist-Local-Player: 1, 1\r\n"}, {echo, "Cassist-Local-Player:\r\n"},
                {echo, "Cassist-Local-Player : 1\r\n"}, {echo, echo + "Cassist-Session-Watch: 1\r\n"},
                {echo, echo + "Sec-WebSocket-Extensions: permessage-deflate\r\n"}, {"cassist.app.v1", "cassist.app.v2"},
                {"Sec-WebSocket-Accept: ", "Sec-WebSocket-Accept: A"}, {" 101 ", " 200 "}}) {
            var client = new Client(engine);
            client.open();
            try (var peer = engine.handshake()) {
                peer.write(changed(Peer.accepted(peer.request()), change[0], change[1]));
                client.refused(Refusal.UPDATE_NEEDED, 0);
                assertEquals(List.of(), peer.rest());
            }
        }
        var client = new Client(engine);
        client.open();
        var peer = engine.handshake();
        peer.write(changed(changed(Peer.accepted(peer.request()), "Cassist-Local-Player", "cassist-local-player"), "websocket", "WebSocket"));
        peer.send(HELLO);
        client.connected();
    }

    @Test public void theHelloMustFollowTheContract() throws Exception {
        var engine = new Engine(valid);
        for (String[] change : new String[][]{{"\"maxInFlight\":4", "\"maxInFlight\":1"}, {"\"version\":1", "\"version\":2"},
                {"direct_tls", "relay"}, {"}", ",\"player\":true}"}, {"hello", "welcome"}, {INSTANCE, "engine"}, {"}", ""}}) {
            var client = new Client(engine);
            client.open();
            try (var peer = engine.handshake()) {
                peer.upgrade();
                peer.send(changed(HELLO, change[0], change[1]));
                client.refused(Refusal.UPDATE_NEEDED, 0);
            }
        }
        var client = new Client(engine);
        client.open();
        try (var peer = engine.handshake()) {
            peer.upgrade();
            peer.frame(0x88, new byte[]{3, (byte) 233});
            client.refused(Refusal.UNAVAILABLE, 0); // It is just going away.
        }
    }

    @Test public void sendsNothingToAnUnprovenPeer() throws Exception {
        for (var identity : List.of(valid, expired, early, elsewhere)) {
            var engine = new Engine(identity);
            var client = new Client(engine.server.getLocalPort(), identity == valid ? elsewhere.pin : identity.pin, SocketFactory.getDefault());
            client.open();
            assertEquals(-1, firstByte(engine));
            client.refused(Refusal.NOT_CONFIRMED, 0);
        }
    }

    /** The first byte that the app sends inside TLS, or -1. */
    private static int firstByte(Engine engine) throws IOException {
        try (var peer = engine.handshake()) { return peer.in.read(); }
        catch (SocketTimeoutException silent) { throw new AssertionError("The connection stays open", silent); }
        catch (IOException refused) { return -1; }
    }

    @Test public void offersNothingIfItCannotNoticeSilence() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        client.noticesSilence = false;
        client.open();
        assertEquals(-1, firstByte(engine));
        client.refused(Refusal.UPDATE_NEEDED, 0);
    }

    @Test public void anUnreachablePlayerIsUnavailable() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        client.open();
        engine.accept().close(); // Hangs up before TLS.
        client.refused(Refusal.UNAVAILABLE, 0);

        client = new Client(engine);
        client.open();
        var raw = engine.accept();
        assertEquals(22, raw.getInputStream().read()); // Hangs up during TLS, with a reset.
        raw.close();
        client.refused(Refusal.UNAVAILABLE, 0);

        for (int alert : new int[]{40, 42, 46, 80}) { // Two of these speak of a certificate. They prove nothing.
            client = new Client(engine);
            client.open();
            raw = engine.accept();
            assertEquals(22, raw.getInputStream().read());
            raw.getOutputStream().write(new byte[]{21, 3, 3, 0, 2, 2, (byte) alert});
            client.refused(Refusal.UNAVAILABLE, 0);
        }

        engine.server.close();
        client = new Client(engine);
        client.open();
        client.refused(Refusal.UNAVAILABLE, 0);
        client.binding.invalidate();
        client.open();
        client.refused(Refusal.UNAVAILABLE, 0);
        client.binding = null;
        client.open();
        client.refused(Refusal.UNAVAILABLE, 0);
    }

    @Test public void silenceIsUnavailable() throws Exception {
        var engine = new Engine(valid);
        // One in each phase, all at once, so that this takes the time of one.
        var inTls = new Client(engine);
        inTls.open();
        engine.accept();
        var inUpgrade = new Client(engine);
        inUpgrade.open();
        engine.handshake().request();
        var beforeHello = new Client(engine);
        beforeHello.open();
        engine.handshake().upgrade();
        for (var client : List.of(inTls, inUpgrade, beforeHello)) client.refused(Refusal.UNAVAILABLE, 0);
    }
}
