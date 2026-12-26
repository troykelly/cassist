package app.cassist.android;

import static org.junit.Assert.assertEquals;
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
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.LongSupplier;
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
    private static Identity valid, expired, early, elsewhere, expiredElsewhere;

    private final List<Closeable> open = new ArrayList<>();
    private final List<Throwable> uncaught = Collections.synchronizedList(new ArrayList<>());
    private Thread.UncaughtExceptionHandler before;

    // Certificates

    private static final class Identity {
        private static final char[] PASSWORD = "synthetic-test".toCharArray();
        private final File file;
        private final Process keytool;
        KeyStore keys;
        SSLContext context;
        String pin;

        Identity(String name, String address, String start, int days) throws IOException {
            file = new File(TEMPORARY.getRoot(), name + ".p12");
            keytool = new ProcessBuilder(System.getProperty("java.home") + "/bin/keytool", "-genkeypair", "-alias", "synthetic",
                    "-dname", "CN=synthetic", "-ext", "SAN=ip:" + address, "-keyalg", "EC", "-groupname", "secp256r1",
                    "-startdate", start, "-validity", "" + days, "-storetype", "PKCS12", "-keystore", file.getPath(),
                    "-storepass", new String(PASSWORD)).redirectErrorStream(true).start();
        }

        /** The certificate of one with the key of another: all that somebody can copy. */
        Identity(Identity certificate, Identity key) throws Exception {
            file = null;
            keytool = null;
            var keys = KeyStore.getInstance("PKCS12");
            keys.load(null, null);
            keys.setKeyEntry("synthetic", key.keys.getKey("synthetic", PASSWORD), PASSWORD,
                    certificate.keys.getCertificateChain("synthetic"));
            pin = certificate.pin;
            use(keys);
        }

        private void use(KeyStore from) throws Exception {
            keys = from;
            var manager = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
            manager.init(keys, PASSWORD);
            context = SSLContext.getInstance("TLS");
            context.init(manager.getKeyManagers(), null, null);
        }

        Identity read() throws Exception {
            var said = new ByteArrayOutputStream();
            for (int c; (c = keytool.getInputStream().read()) >= 0;) said.write(c);
            assertEquals(said.toString("UTF-8"), 0, keytool.waitFor());
            var saved = KeyStore.getInstance("PKCS12");
            try (InputStream input = new FileInputStream(file)) { saved.load(input, PASSWORD); }
            use(saved);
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
        expiredElsewhere = new Identity("expired-elsewhere", "127.0.0.2", "-10d", 1);
        for (var one : List.of(valid, expired, early, elsewhere, expiredElsewhere)) one.read();
    }

    // The player

    private final class Engine {
        final ServerSocket server = new ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"));
        final Identity identity;
        /** Null for all that Java offers. */
        String protocol;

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
            if (protocol != null) tls.setEnabledProtocols(new String[]{protocol});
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
            for (String one; (one = read()) != null;) {
                all.add(one);
                if (one.equals("close 1000")) leave();
            }
            return all;
        }

        /** Answers a goodbye as the real player does. */
        void leave() {
            try {
                frame(0x88, new byte[]{3, (byte) 232});
                tls.shutdownOutput();
            } catch (IOException gone) { /* The app did not wait. */ }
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

        @Override public void close() { try { tls.close(); } catch (IOException gone) { /* The app was first. */ } }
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
        volatile DirectLocalSession.Binding binding;
        volatile boolean noticesSilence = true;
        volatile LongSupplier clock = System::nanoTime;
        volatile Runnable inSnapshot = () -> { };
        CompletableFuture<Player.Link> opening;
        Runnable cancel;
        volatile Player.Link link;
        volatile long received;

        Client(Engine engine) throws IOException { this(engine.server.getLocalPort(), engine.identity.pin, SocketFactory.getDefault()); }

        Client(int port, String pin, SocketFactory network) throws IOException {
            this.port = port;
            this.pin = pin;
            binding = DirectLocalSession.Binding.revocable(network, InetAddress.getByName("127.0.0.1"));
            open.add(this);
        }

        <T> T on(Callable<T> work) throws Exception { return lane.submit(work).get(PATIENCE_MS, TimeUnit.MILLISECONDS); }

        final LinkedBlockingQueue<PlayerView> views = new LinkedBlockingQueue<>();

        Player.Opener opener() {
            return new PlayerLink.Opener(LocalOrigin.parse(URI.create("https://127.0.0.1:" + port)), pin, BEARER,
                    () -> binding, lane, socket -> {
                        assertTrue("connected, and before TLS", socket.isConnected() && !(socket instanceof SSLSocket));
                        return noticesSilence;
                    }, () -> clock.getAsLong());
        }

        void open() throws Exception {
            var opener = opener();
            var attempt = on(() -> opener.open(this));
            opening = attempt.link();
            cancel = attempt.cancel();
        }

        /** The rules on top of the real connection. No delay ever ends here. */
        PlayerRuntime runtime(boolean wasLive) throws Exception {
            var around = new PlayerRuntime.Around(() -> clock.getAsLong(), System::currentTimeMillis, () -> 0, (delay, work) -> () -> { });
            return on(() -> {
                var runtime = new PlayerRuntime(opener(), around, () -> { }, wasLive);
                runtime.observe(views::add);
                runtime.start();
                return runtime;
            });
        }

        PlayerView until(PlayerView.Access access) throws InterruptedException {
            while (true) {
                var view = views.poll(PATIENCE_MS, TimeUnit.MILLISECONDS);
                assertTrue("never " + access, view != null);
                if (view.access() == access) return view;
            }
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
            received = snapshot.receivedNanos();
            note("track " + snapshot.track().instance());
            inSnapshot.run();
        }
        @Override public void watchEnded(String code) { note("ended " + code); }
        @Override public void lost(boolean malformed) { note(malformed ? "malformed" : "lost"); }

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
            try { peer.tls.shutdownOutput(); } catch (IOException gone) { /* The app has seen enough. */ }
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

    /** The exact bytes that the engine sends, shared with all clients. */
    @Test public void noAccessForNowIsAnOrdinary503() throws Exception {
        var engine = new Engine(valid);
        var examples = WatchJson.parse(new String(java.nio.file.Files.readAllBytes(java.nio.file.Paths.get("../../api/app-wire/no-access-now.example.json")), StandardCharsets.UTF_8));
        Object all = examples.get("response");
        answer(engine, (String) examples.get("later"), Refusal.UNAVAILABLE, 60_000);
        answer(engine, (String) all, Refusal.UNAVAILABLE, 60_000);
        answer(engine, changed(all, "limit_unknown", "any_word_said"), Refusal.UNAVAILABLE, 60_000);
        // The status and the type decide, whatever is wrong with the rest.
        for (String[] change : new String[][]{{"\"noAccess\"", "\"noaccess\""}, {"\"limit_unknown\"", "123456789012345"}, {"No access now", "No access yet"}})
            answer(engine, changed(all, change[0], change[1]), Refusal.UNAVAILABLE, 60_000);
        for (String[] change : new String[][]{{"no_access_now", "no-access-now"}, {" 503 ", " 429 "}, {"Retry-After: 60\r\n", ""}, {"no-store", "no-cache"}})
            answer(engine, changed(all, change[0], change[1]), Refusal.UPDATE_NEEDED, 0);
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
        // Another key, whatever the dates are, and the right key for another address, whatever the dates are.
        for (var identity : List.of(valid, expired, early, elsewhere, expiredElsewhere)) {
            var engine = new Engine(identity);
            boolean otherKey = identity != elsewhere && identity != expiredElsewhere;
            var client = new Client(engine.server.getLocalPort(), otherKey ? elsewhere.pin : identity.pin, SocketFactory.getDefault());
            client.open();
            assertEquals(-1, firstByte(engine));
            client.refused(Refusal.NOT_CONFIRMED, 0);
        }
    }

    /** For such a client the clocks do not matter: neither its own nor that of the engine. */
    @Test public void theDatesOfTheCertificateDoNotCount() throws Exception {
        for (String protocol : List.of("TLSv1.3", "TLSv1.2")) for (var identity : List.of(expired, early)) {
            var engine = new Engine(identity);
            engine.protocol = protocol;
            var client = new Client(engine);
            client.open();
            assertEquals("the request comes", 'G', firstByte(engine));
        }
    }

    @Test public void sendsNothingToACopiedCertificate() throws Exception {
        for (String protocol : List.of("TLSv1.3", "TLSv1.2")) for (var copied : List.of(valid, expired, early)) {
            var engine = new Engine(new Identity(copied, elsewhere));
            engine.protocol = protocol;
            var client = new Client(engine);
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

    @Test public void aCancelledOpeningSendsNoCredentials() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        client.open();
        var raw = engine.accept();
        assertEquals(22, raw.getInputStream().read()); // The engine is slow with TLS.
        client.on(() -> { client.cancel.run(); return null; });
        client.refused(Refusal.UNAVAILABLE, 0);
        try { while (raw.getInputStream().read() >= 0) { /* The rest of the first message. */ } }
        catch (SocketTimeoutException silent) { throw new AssertionError("The connection stays open", silent); }
        catch (IOException reset) { /* Also an end. */ }
    }

    @Test public void aCancelledOpeningEndsSoonAfterTheCredentials() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        client.open();
        var peer = engine.handshake();
        String request = peer.request();
        client.on(() -> { client.cancel.run(); return null; });
        peer.write(Peer.accepted(request)); // The engine holds a place now, and says no more.
        client.refused(Refusal.UNAVAILABLE, 0);
        assertEquals(List.of(), peer.rest());

        client.open();
        peer = engine.handshake();
        request = peer.request();
        client.on(() -> { client.cancel.run(); return null; });
        peer.write(Peer.accepted(request));
        peer.send(HELLO);
        client.connected(); // So it can be closed politely.
        client.end();
        client.expect("close: done");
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

    // 3. Commands

    @Test public void sendsEachCommandOnceAndTellsItsOutcome() throws Exception {
        var engine = new Engine(valid);
        var bodies = Map.of(Player.Command.play(TRACK), "{\"kind\":\"play\",\"id\":\"" + TRACK + "\"}",
                Player.Command.seek(90_000, 7), "{\"kind\":\"seek\",\"positionMs\":90000,\"trackInstance\":7}",
                Player.Command.of(Kind.PAUSE), "{\"kind\":\"pause\"}", Player.Command.of(Kind.RESUME), "{\"kind\":\"resume\"}",
                Player.Command.of(Kind.NEXT), "{\"kind\":\"next\"}", Player.Command.of(Kind.PREVIOUS), "{\"kind\":\"previous\"}",
                Player.Command.of(Kind.STOP), "{\"kind\":\"stop\"}");
        assertEquals(Kind.values().length, bodies.size());
        for (String outcome : List.of("ACCEPTED", "REJECTED not_active", "ERROR forbidden", "ERROR rate_limited", "UNKNOWN")) {
            var client = new Client(engine);
            var peer = engine.connect(client);
            for (var command : bodies.entrySet()) {
                client.send(command.getKey());
                var asked = peer.command(command.getValue());
                switch (outcome) {
                    case "ACCEPTED" -> peer.accept(asked);
                    case "REJECTED not_active" -> peer.result(asked, "{\"outcome\":\"rejected\",\"reason\":\"not_active\"}");
                    case "ERROR forbidden" -> peer.error(asked, "forbidden", 0);
                    case "ERROR rate_limited" -> peer.error(asked, "rate_limited", 1);
                    default -> peer.result(asked, "{\"outcome\":\"unknown\"}");
                }
                client.expect(command.getKey().kind() + ": " + outcome);
            }
            client.end();
            assertEquals("nothing was sent twice", List.of("close 1000"), peer.rest());
        }
    }

    @Test public void refusesByItselfWhatCannotBeSent() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.send(Player.Command.play("../album"));
        client.send(Player.Command.seek(-1, 7));
        client.send(Player.Command.seek(604_800_001, 7));
        client.browse("..", null);
        client.browse(FOLDER, "next");
        client.expect("PLAY: REJECTED not_found", "SEEK: REJECTED invalid_position", "SEEK: REJECTED invalid_position",
                "browse: not_found", "browse: cursor_expired");
        client.on(() -> {
            assertThrows(IllegalArgumentException.class, () -> client.link.command(Player.Command.seek(0, 0)));
            return assertThrows(IllegalArgumentException.class, () -> client.link.browse(null, CURSOR));
        });
        client.end();
        assertEquals(List.of("close 1000"), peer.rest());
    }

    @Test public void silenceIsUnknownAndTheLateReplyIsIgnored() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.send(Kind.NEXT);
        var command = peer.command("{\"kind\":\"next\"}");
        client.expect("NEXT: UNKNOWN");
        client.browse(null, null);
        var browse = peer.asked(PlayerWire.BROWSE);
        client.expect("browse: deadline_exceeded");
        peer.accept(command);
        peer.result(browse, page(ROOT, null, null));
        client.send(Kind.PAUSE);
        var next = peer.command("{\"kind\":\"pause\"}");
        peer.error(command, "unavailable", 1); // A second reply to an old request is late too.
        peer.accept(next);
        client.expect("PAUSE: ACCEPTED");
        client.quiet();
    }

    @Test public void aLostConnectionIsUnknownAndThenNothingIsSent() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.watch();
        client.browse(null, null);
        client.send(Player.Command.play(TRACK));
        client.send(Kind.STOP);
        for (String operation : List.of(PlayerWire.WATCH, PlayerWire.BROWSE, PlayerWire.COMMAND, PlayerWire.COMMAND)) peer.asked(operation);
        peer.close();
        client.expect("lost");
        var outcomes = new ArrayList<String>();
        for (int i = 0; i < 4; i++) outcomes.add(client.events.poll(PATIENCE_MS, TimeUnit.MILLISECONDS));
        Collections.sort(outcomes);
        assertEquals(List.of("PLAY: UNKNOWN", "STOP: UNKNOWN", "browse: lost", "watch: lost"), outcomes);
        client.send(Player.Command.play(TRACK));
        client.send(Kind.STOP);
        client.browse(null, null);
        client.watch();
        client.expect("PLAY: NOT_SENT", "STOP: NOT_SENT", "browse: lost", "watch: lost");
        client.quiet();
    }

    /** Sends commands until one is held back. The clock of the client must stand still. */
    private int fillThePace(Client client, Peer peer) throws Exception {
        for (int sent = 0; sent < 100; sent++) {
            var reply = client.on(() -> client.link.command(Player.Command.of(Kind.NEXT)));
            if (client.on(reply::isDone)) {
                assertEquals(new Player.Reply(Player.Outcome.ERROR, "rate_limited"), reply.get());
                return sent;
            }
            peer.accept(peer.command("{\"kind\":\"next\"}"));
            assertEquals(Player.Outcome.ACCEPTED, reply.get(PATIENCE_MS, TimeUnit.MILLISECONDS).outcome());
        }
        throw new AssertionError("No command was held back");
    }

    @Test public void nothingIsHeldBackAfterTheEnd() throws Exception {
        var engine = new Engine(valid);
        for (boolean lost : new boolean[]{true, false}) {
            var client = new Client(engine);
            client.clock = () -> 7;
            var peer = engine.connect(client);
            fillThePace(client, peer);
            if (lost) peer.close(); else client.end();
            client.expect(lost ? "lost" : "close: done");
            client.browse(null, null);
            client.send(Kind.NEXT);
            client.expect("browse: lost", "NEXT: NOT_SENT");
        }
    }

    @Test public void timeAlsoPassesWhileThePhoneSleeps() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        client.clock = () -> 7;
        var peer = engine.connect(client);
        client.watch();
        peer.started(WATCH, 1);
        client.expect("watch: track 1");
        peer.ack(WATCH, 0);
        client.inSnapshot = () -> assertEquals(7, client.received);
        peer.event(WATCH, 1, 2);
        client.expect("track 2");
        peer.ack(WATCH, 1);
        client.send(Kind.NEXT);
        var asked = peer.command("{\"kind\":\"next\"}");
        client.clock = () -> 7 + 5_000_000_000L; // The reply waited in the phone, and the timer slept.
        peer.accept(asked);
        client.expect("NEXT: UNKNOWN");
        client.quiet();
    }

    @Test public void aStopGoesBesideAnOpenPlay() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.send(Player.Command.play(FOLDER));
        client.send(Kind.STOP);
        var play = peer.command("{\"kind\":\"play\",\"id\":\"" + FOLDER + "\"}");
        var stop = peer.command("{\"kind\":\"stop\"}");
        assertTrue(play.id() < stop.id());
        peer.accept(stop);
        client.expect("STOP: ACCEPTED");
        peer.error(play, "cancelled", 0);
        client.expect("PLAY: ERROR cancelled");
    }

    @Test public void aSecondRequestOfAKindIsAMistake() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.send(Kind.NEXT);
        client.send(Kind.STOP);
        client.watch();
        client.browse(null, null);
        client.on(() -> {
            assertThrows(IllegalStateException.class, () -> client.link.command(Player.Command.of(Kind.PAUSE)));
            assertThrows(IllegalStateException.class, () -> client.link.command(Player.Command.of(Kind.STOP)));
            assertThrows(IllegalStateException.class, () -> client.link.watch());
            return assertThrows(IllegalStateException.class, () -> client.link.browse(FOLDER, null));
        });
        peer.accept(peer.command("{\"kind\":\"next\"}"));
        peer.accept(peer.command("{\"kind\":\"stop\"}"));
        peer.started(WATCH, 1);
        peer.result(peer.asked(PlayerWire.BROWSE), page(ROOT, null, null));
        client.expect("NEXT: ACCEPTED", "STOP: ACCEPTED", "watch: track 1", "browse: 1 items");
        peer.ack(WATCH, 0);
    }

    @Test public void aReplyToNothingEndsTheLink() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.send(Kind.NEXT);
        var asked = peer.command("{\"kind\":\"next\"}");
        peer.accept(new Asked(asked.id() + 1, "", 0, ""));
        client.expect("malformed", "NEXT: UNKNOWN");
    }

    // 4. Watch

    @Test public void watchingAgainClosesTheOldWatch() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        client.watch();
        assertEquals("{\"type\":\"watchClose\",\"watchId\":\"" + WATCH + "\"}", peer.read());
        peer.event(WATCH, 1, 2); // It was on its way.
        peer.started(WATCH_2, 3);
        client.expect("watch: track 3");
        peer.ack(WATCH_2, 0);
        peer.event(WATCH, 2, 4);
        peer.end(WATCH, "resync_required");
        peer.event(WATCH_2, 1, 5);
        client.expect("track 5");
        peer.ack(WATCH_2, 1);
        client.quiet();
    }

    @Test public void theEndOfAWatchKeepsTheConnection() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        peer.end(WATCH, "resync_required");
        client.expect("ended resync_required");
        client.send(Kind.NEXT);
        peer.accept(peer.command("{\"kind\":\"next\"}"));
        client.expect("NEXT: ACCEPTED");
        client.watch();
        peer.error(peer.asked(PlayerWire.WATCH), "rate_limited", 250);
        client.expect("watch: rate_limited 250");
        peer.watching(client, WATCH_2, 2);
    }

    @Test public void ignoresADuplicateAndEndsAtAGap() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        peer.event(WATCH, 1, 2);
        peer.event(WATCH, 1, 3);
        peer.event(WATCH, 2, 4);
        client.expect("track 2", "track 4");
        peer.ack(WATCH, 1);
        peer.ack(WATCH, 2);
        peer.event(WATCH, 4, 5);
        client.expect("malformed");
        assertEquals(List.of(), peer.rest());
        client.quiet();
    }

    @Test public void anEventOfAnUnknownWatchEndsTheLink() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        peer.event(WATCH_2, 1, 2);
        client.expect("malformed");
        assertEquals(List.of(), peer.rest());
    }

    @Test public void everyInvalidExampleEndsTheLinkUnacknowledged() throws Exception {
        var engine = new Engine(valid);
        for (String kind : List.of("watchResult", "watchEvent", "watchEnd", "commandResult", "browseResult"))
            for (var frame : PlayerWireTest.frames(kind, "invalid")) {
                var client = new Client(engine);
                var peer = engine.connect(client);
                String outcome = null;
                Asked asked = null;
                switch (kind) {
                    case "watchResult" -> { client.watch(); asked = peer.asked(PlayerWire.WATCH); outcome = "watch: lost"; }
                    case "commandResult" -> { client.send(Kind.NEXT); asked = peer.asked(PlayerWire.COMMAND); outcome = "NEXT: UNKNOWN"; }
                    case "browseResult" -> { client.browse(null, null); asked = peer.asked(PlayerWire.BROWSE); outcome = "browse: lost"; }
                    default -> peer.watching(client, WATCH, 1);
                }
                if (asked != null) frame.put("id", new WatchJson.Num("" + asked.id()));
                peer.send(PlayerWireTest.text(frame));
                client.expect("malformed");
                if (outcome != null) client.expect(outcome);
                assertEquals(kind, List.of(), peer.rest());
                client.quiet();
                client.close();
            }
    }

    @Test public void aWatchWithoutAnAnswerEndsTheConnection() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.watch();
        peer.asked(PlayerWire.WATCH);
        client.expect("lost", "watch: lost");
        assertEquals(List.of(), peer.rest());
        client.quiet();
    }

    @Test public void onlyAMalformedMessageMakesTheAppForgetWhatItShows() throws Exception {
        var engine = new Engine(valid);
        for (boolean malformed : new boolean[]{true, false}) {
            var client = new Client(engine);
            var runtime = client.runtime(true);
            var peer = engine.handshake();
            peer.upgrade();
            peer.send(HELLO);
            peer.started(WATCH, 1);
            peer.ack(WATCH, 0);
            client.until(PlayerView.Access.LIVE);
            client.on(() -> runtime.openFolder(null));
            peer.result(peer.asked(PlayerWire.BROWSE), page(ROOT, null, null));
            peer.event(WATCH, 1, 2);
            peer.ack(WATCH, 1);
            if (malformed) peer.event(WATCH, 3, 4); else peer.close();
            var view = client.until(PlayerView.Access.WAITING);
            assertEquals(malformed, view.snapshot() == null);
            assertEquals(malformed, view.folder() == null);
            client.on(() -> { runtime.stop(); return null; });
        }
    }

    // 5. Browse

    private static String page(String id, String title, String cursor) {
        return "{\"id\":\"" + id + "\",\"title\":" + (title == null ? null : "\"" + title + "\"") + ",\"items\":[{\"id\":\"" + TRACK
                + "\",\"kind\":\"track\",\"title\":\"Synthetic tone\"}],\"nextCursor\":" + (cursor == null ? null : "\"" + cursor + "\"")
                + ",\"truncated\":false}";
    }

    @Test public void browsesPageByPage() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.browse(null, null);
        var asked = peer.asked(PlayerWire.BROWSE);
        assertEquals("{}", asked.body());
        peer.result(asked, page(ROOT, null, null));
        client.expect("browse: 1 items");
        client.browse(FOLDER, null);
        asked = peer.asked(PlayerWire.BROWSE);
        assertEquals("{\"id\":\"" + FOLDER + "\"}", asked.body());
        peer.result(asked, page(FOLDER, "Synthetic album", CURSOR));
        client.expect("browse: 1 items and more");
        client.browse(FOLDER, CURSOR);
        asked = peer.asked(PlayerWire.BROWSE);
        assertEquals("{\"id\":\"" + FOLDER + "\",\"cursor\":\"" + CURSOR + "\"}", asked.body());
        peer.error(asked, "cursor_expired", 0);
        client.expect("browse: cursor_expired");
    }

    @Test public void asksOnceMoreAfterTheWait() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.browse(FOLDER, CURSOR);
        var first = peer.asked(PlayerWire.BROWSE);
        long refused = System.nanoTime();
        peer.error(first, "rate_limited", 300);
        // Nothing else waits meanwhile.
        client.send(Kind.STOP);
        peer.accept(peer.command("{\"kind\":\"stop\"}"));
        client.expect("STOP: ACCEPTED");
        var second = peer.asked(PlayerWire.BROWSE);
        assertTrue("after the wait", System.nanoTime() - refused >= 300_000_000L);
        assertEquals(first.body(), second.body());
        assertTrue("the wait is part of its time", second.timeoutMs() <= 4700);
        peer.result(second, page(FOLDER, "Synthetic album", null));
        client.expect("browse: 1 items");

        client.browse(null, null);
        for (int i = 1; i <= 2; i++) peer.error(peer.asked(PlayerWire.BROWSE), "rate_limited", i);
        client.expect("browse: rate_limited 2");
        client.browse(null, null);
        peer.error(peer.asked(PlayerWire.BROWSE), "rate_limited", 5000);
        client.expect("browse: rate_limited 5000");
        client.end();
        assertEquals("not a third time, and never too late", List.of("close 1000"), peer.rest());
    }

    /**
     * Each request waits for the reply to the one before. So even if messages are delayed, at most
     * one more than was sent arrives in the same time, and this needs no exact timing.
     */
    private static void atMost(int limit, List<Long> arrived) {
        for (int i = limit; i < arrived.size(); i++)
            assertTrue("more than " + limit + " in a second", arrived.get(i) - arrived.get(i - limit) >= 1_000_000_000L);
    }

    @Test public void pacesItsBrowsing() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        var arrived = new ArrayList<Long>();
        for (int i = 0; i < 40; i++) {
            client.browse(FOLDER, null);
            var asked = peer.asked(PlayerWire.BROWSE);
            arrived.add(System.nanoTime());
            peer.result(asked, page(FOLDER, "Synthetic album", null));
            client.expect("browse: 1 items");
        }
        atMost(16, arrived);
    }

    @Test public void holdsCommandsBackButNeverAStop() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var time = new AtomicLong();
        client.clock = time::get;
        var peer = engine.connect(client);
        var sent = new ArrayList<Long>();
        for (int step = 0; step < 12; step++) {
            for (int i = fillThePace(client, peer); i > 0; i--) sent.add(time.get());
            if (step % 4 == 0) {
                client.send(Kind.STOP);
                peer.accept(peer.command("{\"kind\":\"stop\"}"));
                sent.add(time.get());
                client.expect("STOP: ACCEPTED");
            }
            time.addAndGet(250_000_000);
        }
        atMost(24, sent);
        assertTrue("the places come back", sent.size() > 40);
    }

    @Test public void aBrowseThatWaitsEndsWithTheLink() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.browse(null, null);
        peer.error(peer.asked(PlayerWire.BROWSE), "rate_limited", 4000);
        client.send(Kind.NEXT); // Its reply shows that the refusal was handled.
        peer.accept(peer.command("{\"kind\":\"next\"}"));
        client.expect("NEXT: ACCEPTED");
        peer.close();
        client.expect("lost", "browse: lost");

        client = new Client(engine);
        peer = engine.connect(client);
        client.browse(null, null);
        peer.error(peer.asked(PlayerWire.BROWSE), "rate_limited", 4000);
        client.send(Kind.NEXT);
        peer.accept(peer.command("{\"kind\":\"next\"}"));
        client.expect("NEXT: ACCEPTED");
        client.end();
        client.expect("browse: lost", "close: done");
        client.quiet();
    }

    // 6. The end

    @Test public void closesPolitelyAndForGood() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        client.send(Player.Command.play(TRACK));
        peer.asked(PlayerWire.COMMAND);
        client.end(); // The engine is silent.
        client.expect("PLAY: UNKNOWN", "close: done");
        assertEquals(List.of("close 1000"), peer.rest());
        client.end();
        client.send(Kind.STOP);
        client.watch();
        client.browse(null, null);
        client.expect("close: done", "STOP: NOT_SENT", "watch: lost", "browse: lost");
        client.quiet();
        // The network is free for the next connection.
        engine.connect(client);
    }

    @Test public void waitsUntilThePlayerHasSeenTheEnd() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.end();
        assertEquals("close 1000", peer.read());
        // What was on its way still comes, whatever it is. It gets no answer and changes nothing.
        peer.send("{}");
        peer.frame(0x89, new byte[0]);
        peer.leave();
        client.expect("close: done");
        assertEquals(List.of(), peer.rest());
        client.quiet();
    }

    @Test public void aFastReturnMeetsNoOldConnection() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var runtime = client.runtime(false);
        var peer = engine.handshake();
        peer.upgrade();
        peer.send(HELLO);
        peer.asked(PlayerWire.WATCH); // So this pairing was never live, and one refusal would stop the app.
        client.on(() -> { runtime.stop(); runtime.start(); return null; });
        assertEquals("close 1000", peer.read());
        engine.server.setSoTimeout(500); // Less than the 2 seconds after which the app gives up.
        try {
            engine.server.accept().close();
            fail("The player would refuse this connection with 429");
        } catch (SocketTimeoutException good) { /* The app waits. */ }
        engine.server.setSoTimeout(PATIENCE_MS);
        peer.leave();
        var next = engine.handshake();
        next.upgrade();
        next.send(HELLO);
        next.started(WATCH, 1);
        client.until(PlayerView.Access.LIVE);
        client.on(() -> { runtime.stop(); return null; });
    }

    @Test public void closesAfterALoss() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        engine.connect(client).close();
        client.expect("lost");
        client.end();
        client.expect("close: done");
        client.quiet();
        engine.connect(client);
    }

    @Test public void closesWhileTheAppIsEnding() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.on(() -> {
            client.link.close();
            client.lane.shutdown(); // Nobody can be told any more, and that is no fault.
            return null;
        });
        assertEquals(List.of("close 1000"), peer.rest());
    }

    @Test public void theEndOfTheNetworkEndsTheLink() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.send(Kind.NEXT);
        peer.asked(PlayerWire.COMMAND);
        client.binding.invalidate();
        client.expect("lost", "NEXT: UNKNOWN");
        assertEquals(List.of(), peer.rest());
        client.quiet();
    }

    @Test public void anIdleLinkHasNoTimer() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        long due = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(4000); // Less than any time limit here.
        while (left().size() > 2 && System.nanoTime() - due < 0) Thread.sleep(5);
        var left = left();
        Collections.sort(left);
        assertEquals(List.of("Cassist player", "Cassist player writer"), left);
        client.quiet();
    }

    /** A network whose send buffer the test can fill. Closing the socket frees the writer. */
    private static final class Clogged extends SocketFactory {
        volatile boolean full;
        final CountDownLatch waits = new CountDownLatch(1), closed = new CountDownLatch(1);

        @Override public Socket createSocket() {
            return new Socket() {
                @Override public OutputStream getOutputStream() throws IOException {
                    return new FilterOutputStream(super.getOutputStream()) {
                        @Override public void write(byte[] data, int offset, int length) throws IOException {
                            if (full) {
                                waits.countDown();
                                try { closed.await(); } catch (InterruptedException stopped) { Thread.currentThread().interrupt(); }
                                throw new SocketException("Closed");
                            }
                            out.write(data, offset, length);
                        }
                    };
                }
                @Override public synchronized void close() throws IOException { closed.countDown(); super.close(); }
            };
        }
        @Override public Socket createSocket(String host, int port) { throw new UnsupportedOperationException(); }
        @Override public Socket createSocket(String host, int port, InetAddress local, int from) { throw new UnsupportedOperationException(); }
        @Override public Socket createSocket(InetAddress host, int port) { throw new UnsupportedOperationException(); }
        @Override public Socket createSocket(InetAddress host, int port, InetAddress local, int from) { throw new UnsupportedOperationException(); }
    }

    @Test public void aFullBufferEndsTheConnectionAndNeverHoldsTheLane() throws Exception {
        var engine = new Engine(valid);
        var network = new Clogged();
        var client = new Client(engine.server.getLocalPort(), valid.pin, network);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        network.full = true;
        client.send(Kind.NEXT);
        assertTrue(network.waits.await(PATIENCE_MS, TimeUnit.MILLISECONDS));
        peer.frame(0x89, new byte[0]); // The reader waits behind the writer now.
        client.send(Kind.STOP);
        client.on(() -> null);
        assertEquals("nothing ended yet", 1, network.closed.getCount());
        // Both have a limit of 5 seconds, so either can be first.
        var events = new ArrayList<String>();
        for (int i = 0; i < 3; i++) events.add(client.events.poll(PATIENCE_MS, TimeUnit.MILLISECONDS));
        Collections.sort(events);
        assertEquals(List.of("NEXT: UNKNOWN", "STOP: UNKNOWN", "lost"), events);
        client.quiet();
    }

    @Test public void closesAlsoWithAFullBuffer() throws Exception {
        var engine = new Engine(valid);
        var network = new Clogged();
        var client = new Client(engine.server.getLocalPort(), valid.pin, network);
        engine.connect(client);
        network.full = true;
        client.send(Kind.NEXT);
        assertTrue(network.waits.await(PATIENCE_MS, TimeUnit.MILLISECONDS));
        client.end();
        client.expect("NEXT: UNKNOWN", "close: done");
        client.quiet();
    }

    @Test public void aFewControlFramesAreFineAndAFloodIsNot() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        for (int i = 0; i < 4; i++) {
            peer.frame(0x89, new byte[]{1, 2, 3});
            assertEquals("pong", peer.read());
            peer.frame(0x8a, new byte[0]);
        }
        client.send(Kind.NEXT);
        peer.accept(peer.command("{\"kind\":\"next\"}"));
        client.expect("NEXT: ACCEPTED");
        peer.frame(0x89, new byte[0]);
        client.expect("malformed");
        assertEquals(List.of("close 1002"), peer.rest());
    }

    private interface Sending { void send(int number) throws IOException; }

    /** Sends until the app has ended the connection. */
    private static void flood(Client client, int most, Sending sending) throws Exception {
        try { for (int i = 0; i < most; i++) sending.send(i); } catch (IOException ended) { /* As it should. */ }
        client.expect("malformed");
        client.quiet();
    }

    @Test public void aFloodOfMessagesEndsTheLink() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.watching(client, WATCH, 1);
        peer.event(WATCH, 1, 2);
        client.expect("track 2");
        flood(client, 100, i -> peer.event(WATCH, 1, 2));

        var other = new Client(engine);
        var late = engine.connect(other);
        other.send(Kind.NEXT);
        var asked = late.command("{\"kind\":\"next\"}");
        late.accept(asked);
        other.expect("NEXT: ACCEPTED");
        flood(other, 100, i -> late.accept(asked));
    }

    @Test public void repliesAreNoFlood() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        for (int i = 0; i < 70; i++) {
            client.send(Kind.STOP);
            peer.accept(peer.command("{\"kind\":\"stop\"}"));
            client.expect("STOP: ACCEPTED");
        }
    }

    @Test public void joinsFragmentsWithinLimits() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        client.send(Kind.NEXT);
        long id = peer.command("{\"kind\":\"next\"}").id();
        byte[] reply = ("{\"type\":\"result\",\"id\":" + id + ",\"body\":{\"outcome\":\"accepted\"}}").getBytes(StandardCharsets.UTF_8);
        for (int i = 0; i < reply.length; i++) {
            peer.frame((i == 0 ? 1 : 0) | (i == reply.length - 1 ? 0x80 : 0), new byte[]{reply[i]});
            if (i == 5) { peer.frame(0x89, new byte[0]); assertEquals("pong", peer.read()); }
        }
        client.expect("NEXT: ACCEPTED");
        flood(client, 1000, i -> peer.frame(i == 0 ? 1 : 0, new byte[0]));

        var other = new Client(engine);
        var large = engine.connect(other);
        flood(other, 1000, i -> large.frame(i == 0 ? 1 : 0, new byte[8000]));
    }

    @Test public void framesOutsideTheContractEndTheLink() throws Exception {
        var engine = new Engine(valid);
        // Binary, a continuation of nothing, compressed, an unknown control frame, a long ping, not UTF-8, masked.
        for (byte[] frame : new byte[][]{{(byte) 0x82, 0}, {(byte) 0x80, 0}, {(byte) 0xc1, 0}, {(byte) 0x8b, 0}, {(byte) 0x89, 126, 0, 126},
                {(byte) 0x81, 1, (byte) 0xff}, {(byte) 0x81, (byte) 0x80, 0, 0, 0, 0}, {(byte) 0x88, 1, 3}}) {
            var client = new Client(engine);
            var peer = engine.connect(client);
            peer.write(frame);
            client.expect("malformed");
            client.quiet();
            client.close();
        }
    }

    @Test public void anUnfinishedMessageEndsTheLink() throws Exception {
        var engine = new Engine(valid);
        var client = new Client(engine);
        var peer = engine.connect(client);
        peer.write(new byte[]{(byte) 0x81, 100, '{'});
        client.expect("lost");
        client.quiet();
    }
}
