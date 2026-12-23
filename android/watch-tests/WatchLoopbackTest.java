package app.cassist.android;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.security.*;
import java.util.*;
import java.util.concurrent.*;
import javax.net.SocketFactory;
import javax.net.ssl.*;

public final class WatchLoopbackTest {
    private static final String A = "AAAAAAAAAAAAAAAAAAAAAA", B = "BBBBBBBBBBBBBBBBBBBBBA";
    private static final String BEARER = "A".repeat(43);
    private static final String HELLO = "{\"type\":\"hello\",\"version\":1,\"engineInstance\":\"engine\",\"connectionId\":\"" + A + "\",\"binding\":\"direct_tls\",\"maxInFlight\":1}";
    private static final String CAP = "{\"engineInstance\":\"engine\",\"permission\":\"read\",\"features\":{\"sessionControl\":\"unsupported\",\"queueEditing\":\"unsupported\",\"seek\":\"unsupported\",\"presentationEvidence\":\"unsupported\",\"graphEditing\":\"unsupported\",\"sessionWatch\":\"available\"},\"targetSetIds\":[],\"graphIds\":[],\"maxSessions\":32,\"maxQueueEntries\":128}";
    private static final String DETAIL = "{\"scope\":\"detail\",\"revision\":\"\\\"r\\\"\",\"session\":{\"id\":\"id\",\"targetSetId\":\"target\",\"commandedState\":\"stopped\",\"activeEntryId\":null,\"contentGeneration\":null,\"queue\":[],\"cursor\":\"c\"},\"status\":{\"sessionId\":\"id\",\"controlRevision\":\"\\\"r\\\"\",\"commandedState\":\"stopped\",\"activeEntryId\":null,\"contentGeneration\":null,\"presentation\":{\"state\":\"unknown\"}}}";
    private final SSLContext context;
    private final String pin;

    private WatchLoopbackTest(String file) throws Exception {
        char[] password = "synthetic-test".toCharArray();
        KeyStore keys = KeyStore.getInstance("PKCS12");
        try (InputStream input = new FileInputStream(file)) { keys.load(input, password); }
        var manager = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        manager.init(keys, password);
        context = SSLContext.getInstance("TLS"); context.init(manager.getKeyManagers(), null, null);
        pin = Base64.getUrlEncoder().withoutPadding().encodeToString(MessageDigest.getInstance("SHA-256")
                .digest(keys.getCertificate("synthetic").getPublicKey().getEncoded()));
    }

    public static void main(String[] args) throws Exception {
        var tests = new WatchLoopbackTest(args[0]);
        tests.roundTrip(); tests.unsupported(); tests.detailNegotiation(); tests.badUpgrade(); tests.badFrame(); tests.badIdentity();
        tests.composedIdleAndRetirement();
        tests.composedEvents();
        tests.composedUncertainty(false);
        tests.composedUncertainty(true);
        tests.pairingRecovery();
        tests.foregroundHandoff();
        tests.foregroundPrestartClose();
        tests.foregroundNetworkFactory();
        tests.foregroundNetworkCloseRace();
        tests.foregroundNetworkRetryWait();
        tests.foregroundNetworkBeforeUpgrade();
        tests.foregroundNetworkBeforePairPost();
        tests.foregroundRefusals();
        tests.foregroundRetirement(false);
        tests.foregroundRetirement(true);
        tests.foregroundQueuedLive();
        tests.libraryOnlyOwner();
        for (var rejection : LibraryRejection.values()) tests.libraryAdmission(rejection);
        tests.localOriginParity();
        tests.pairingReceiptInstance();
        tests.pairingTruncatedStatuses();
        for (String invalid : List.of("{\"x\":1,\"x\":2}", "{\"x\":\"\\uD800\"}", "{\"x\":01}", "{\"x\":true}{}", "{".repeat(100)))
            reject(() -> WatchJson.parse(invalid));
        reject(() -> SessionWatch.validateDetail(WatchJson.parse(DETAIL.replace("\\\"r\\\"", "\\\"x\\\"").replace("\"cursor\":\"c\"", "\"cursor\":\"!\"")), "id", 0));
        System.out.println("Pinned WSS/session watch JVM checks passed");
    }

    private void pairingRecovery() throws Exception {
        var held = new CountDownLatch(1);
        try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 2, InetAddress.getByName("127.0.0.1"))) {
            listener.setSoTimeout(5000);
            var peer = new FutureTask<Void>(() -> {
                byte[] first;
                try (var socket = listener.accept()) { first = pairingBody(socket); } // lost receipt after send
                try (var socket = listener.accept()) {
                    check(Arrays.equals(first, pairingBody(socket)));
                    pairingReceipt(socket, ",\"engineInstance\":\"" + A + "\"");
                }
                try (var socket = listener.accept()) {
                    byte[] fresh = pairingBody(socket);
                    check(!Arrays.equals(first, fresh));
                    held.countDown();
                    check(socket.getInputStream().read() == -1);
                }
                return null;
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            byte[] envelope = ("{\"version\":1,\"origin\":\"https://localhost:" + listener.getLocalPort() +
                    "\",\"spkiSha256\":\"" + pin + "\",\"grant\":\"" + BEARER + "\"}").getBytes(StandardCharsets.US_ASCII);
            var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
            try (var client = new PairingClient(binding)) {
                var receipt = client.redeemTrustedEnvelope(envelope);
                check(receipt.expiresAtUnixSeconds == 123 && A.equals(receipt.engineInstance));
            }
            var client = new PairingClient(binding);
            try {
                var redeem = new FutureTask<>(() -> client.redeemTrustedEnvelope(envelope));
                var worker = new Thread(redeem); worker.setDaemon(true); worker.start();
                check(held.await(3, TimeUnit.SECONDS));
                client.close();
                try { redeem.get(3, TimeUnit.SECONDS); throw new AssertionError("Cancelled pairing published"); }
                catch (ExecutionException expected) {
                    check(expected.getCause() instanceof PairingClient.Failure failure && failure.outcome == PairingClient.Failure.Outcome.UNCERTAIN);
                }
            } finally { client.close(); }
            peer.get(3, TimeUnit.SECONDS);
        }
    }

    private static void pairingReceipt(Socket socket, String extension) throws IOException {
        pairingReceipt(socket, extension, "read");
    }

    private static void pairingReceipt(Socket socket, String extension, String permission) throws IOException {
        String response = "{\"controllerId\":\"c\",\"accessToken\":\"" + BEARER +
                "\",\"tokenType\":\"Bearer\",\"expiresAtUnixSeconds\":123,\"permission\":\"" + permission + "\"" + extension + "}";
        var out = socket.getOutputStream();
        out.write(("HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: " +
                response.length() + "\r\n\r\n" + response).getBytes(StandardCharsets.US_ASCII));
        out.flush();
    }

    private void foregroundHandoff() throws Exception {
        var lane = new ArrayBlockingQueue<Runnable>(1);
        var states = new ArrayList<ForegroundLibrary.State>();
        var loopback = InetAddress.getByName("127.0.0.1");
        try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 2, loopback)) {
            listener.setSoTimeout(4000);
            var held = new CountDownLatch(1);
            var released = new CountDownLatch(1);
            var peer = new FutureTask<Void>(() -> {
                try (var first = listener.accept()) {
                    pairingBody(first);
                    held.countDown();
                    noApplicationAfterClose(first.getInputStream()); // Retire a physically blocked redemption.
                    released.countDown();
                }
                try (var second = listener.accept()) {
                    pairingBody(second);
                    pairingReceipt(second, ",\"engineInstance\":\"" + A + "\"");
                }
                listener.setSoTimeout(250);
                try (var unexpected = listener.accept()) { check(!unexpected.isConnected()); }
                catch (SocketTimeoutException expected) { return null; }
                throw new AssertionError("Foreground pairing implicitly connected");
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            var binding = DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), loopback);
            var sameAddress = DirectLocalSession.Binding.revocable(binding.network(), binding.address());
            byte[] handoff = envelope("https://localhost:" + listener.getLocalPort());
            try (var foreground = new ForegroundLibrary(() -> System.nanoTime() / 1_000_000, lane::add, states::add)) {
                var first = foreground.choose(binding);
                check(first != null && !foreground.connect(first) && foreground.pair(first, handoff));
                check(held.await(3, TimeUnit.SECONDS));
                check(!foreground.pair(first, handoff));
                var replacement = foreground.choose(sameAddress);
                binding.invalidate();
                check(replacement != null && replacement != first && !foreground.lost(first) && !foreground.connect(replacement));
                check(released.await(3, TimeUnit.SECONDS));
                // Explicit new handoff only; wait for actual worker retirement, not a Future cancellation.
                long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(3);
                while (!foreground.pair(replacement, handoff)) {
                    check(System.nanoTime() < deadline);
                    Thread.sleep(5);
                }
                // Complete the authentic receipt but retire before consuming its queued lane delivery.
                var late = lane.poll(3, TimeUnit.SECONDS);
                check(late != null);
                sameAddress.invalidate(); // Network callback wins; deliberately don't enqueue/pump loss.
                check(!foreground.connect(replacement));
                late.run();
                check(states.get(states.size() - 1).stage() == ForegroundLibrary.Stage.PAIR_UNCERTAIN);
                check(!foreground.lost(replacement) && foreground.choose(sameAddress) == null);
                check(states.stream().noneMatch(s -> s.stage() == ForegroundLibrary.Stage.PAIRED || s.view() != null));
                check(!foreground.connect(replacement));
            } finally { Arrays.fill(handoff, (byte)0); }
            peer.get(4, TimeUnit.SECONDS);
        }
    }

    private void foregroundRefusals() throws Exception {
        for (var expected : List.of(ForegroundLibrary.Stage.DENIED, ForegroundLibrary.Stage.UNSUPPORTED,
                ForegroundLibrary.Stage.PAIR_UNCERTAIN, ForegroundLibrary.Stage.CLOSED)) {
            var lane = new ArrayBlockingQueue<Runnable>(1);
            var states = new ArrayList<ForegroundLibrary.State>();
            var loopback = InetAddress.getByName("127.0.0.1");
            try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 2, loopback)) {
                listener.setSoTimeout(4000);
                var peer = new FutureTask<Void>(() -> {
                    try (var socket = listener.accept()) {
                        pairingBody(socket);
                        if (expected == ForegroundLibrary.Stage.PAIR_UNCERTAIN) {
                            // An ambiguous response after submission, without a retryable transport loss.
                            socket.getOutputStream().write("HTTP/1.1 429 Too Many Requests\r\nRetry-After: invalid\r\nContent-Length: 0\r\n\r\n".getBytes(StandardCharsets.US_ASCII));
                            socket.getOutputStream().flush();
                        } else pairingReceipt(socket, expected == ForegroundLibrary.Stage.UNSUPPORTED ? "" : ",\"engineInstance\":\"" + A + "\"",
                                expected == ForegroundLibrary.Stage.DENIED ? "control" : "read");
                    }
                    listener.setSoTimeout(250);
                    try (var unexpected = listener.accept()) { check(!unexpected.isConnected()); }
                    catch (SocketTimeoutException quiet) { return null; }
                    throw new AssertionError("Rejected foreground receipt caused an implicit retry");
                });
                var thread = new Thread(peer); thread.setDaemon(true); thread.start();
                var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), loopback);
                var dispatchRefused = new CountDownLatch(1);
                try (var foreground = new ForegroundLibrary(() -> System.nanoTime() / 1_000_000,
                        work -> { if (expected == ForegroundLibrary.Stage.CLOSED) { dispatchRefused.countDown(); return false; } return lane.add(work); }, states::add)) {
                    var selection = foreground.choose(binding);
                    check(!foreground.pair(selection, new byte[1025]));
                    check(foreground.pair(selection, envelope("https://localhost:" + listener.getLocalPort())));
                    if (expected == ForegroundLibrary.Stage.CLOSED) {
                        check(dispatchRefused.await(3, TimeUnit.SECONDS));
                        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(3);
                        while (!foreground.retired()) {
                            check(System.nanoTime() < deadline);
                            Thread.sleep(5);
                        }
                        check(foreground.choose(binding) == null);
                        check(states.get(states.size() - 1).stage() == ForegroundLibrary.Stage.PAIRING && lane.isEmpty());
                    } else {
                        drain(lane);
                        check(states.get(states.size() - 1).stage() == expected);
                    }
                    check(!foreground.connect(selection) && !foreground.pair(selection, new byte[]{1}));
                    check(states.stream().noneMatch(s -> s.view() != null));
                }
                peer.get(4, TimeUnit.SECONDS);
            }
        }
    }

    private void foregroundPrestartClose() throws Exception {
        var handle = new ForegroundLibrary[1];
        var network = new MappingFactory(InetAddress.getByName("127.0.0.1"), 0);
        var states = new ArrayList<ForegroundLibrary.State>();
        try (var foreground = new ForegroundLibrary(() -> System.nanoTime() / 1_000_000,
                work -> { throw new AssertionError("Pre-start retirement dispatched work"); }, state -> {
                    states.add(state);
                    if (state.stage() == ForegroundLibrary.Stage.PAIRING) {
                        closeForeground(handle[0]);
                        check(!handle[0].retired()); // The start reservation still owns the envelope.
                    }
                })) {
            handle[0] = foreground;
            var binding = new DirectLocalSession.Binding(network, InetAddress.getByName("127.0.0.1"));
            var selected = foreground.choose(binding);
            check(!foreground.pair(selected, envelope("https://localhost")));
            check(foreground.retired() && foreground.choose(binding) == null);
            check(network.created == 0 && states.size() == 2);
        }
    }

    private static void closeForeground(ForegroundLibrary foreground) { foreground.close(); }

    private static boolean connectionReset(SocketException failure) {
        String message = failure.getMessage();
        return message != null && message.toLowerCase(Locale.ROOT).contains("connection reset");
    }

    private static void noApplicationAfterClose(InputStream input) throws IOException {
        try { check(input.read() == -1); }
        catch (EOFException closed) { /* Abrupt raw close can truncate a TLS read. */ }
        catch (SocketException closed) { if (!connectionReset(closed)) throw closed; }
        catch (SSLException closed) {
            if (closed.getCause() instanceof EOFException ||
                    closed.getCause() instanceof SocketException reset && connectionReset(reset)) return;
            String message = closed.getMessage();
            if (message == null || !(message.contains("Remote host terminated") || message.contains("Unexpected end of file"))) throw closed;
        }
    }

    private void foregroundNetworkFactory() throws Exception {
        var entered = new CountDownLatch(1);
        var release = new CountDownLatch(1);
        var starts = new java.util.concurrent.atomic.AtomicInteger();
        var returned = new Socket() {
            @Override public void connect(SocketAddress target, int timeout) { throw new AssertionError("Invalidated factory connected"); }
        };
        var network = new SocketFactory() {
            @Override public Socket createSocket() throws IOException {
                check(starts.incrementAndGet() == 1);
                entered.countDown();
                try { if (!release.await(3, TimeUnit.SECONDS)) throw new IOException("Factory test deadline"); }
                catch (InterruptedException failure) { Thread.currentThread().interrupt(); throw new IOException(failure); }
                return returned;
            }
            @Override public Socket createSocket(String host, int port) { throw new AssertionError(); }
            @Override public Socket createSocket(String host, int port, InetAddress local, int localPort) { throw new AssertionError(); }
            @Override public Socket createSocket(InetAddress host, int port) { throw new AssertionError(); }
            @Override public Socket createSocket(InetAddress host, int port, InetAddress local, int localPort) { throw new AssertionError(); }
        };
        var binding = DirectLocalSession.Binding.revocable(network, InetAddress.getByName("127.0.0.1"));
        var lane = new ArrayBlockingQueue<Runnable>(1);
        var states = new ArrayList<ForegroundLibrary.State>();
        try (var foreground = new ForegroundLibrary(() -> System.nanoTime() / 1_000_000, lane::add, states::add)) {
            var selection = foreground.choose(binding);
            check(foreground.pair(selection, envelope("https://localhost")));
            try {
                check(entered.await(3, TimeUnit.SECONDS));
                refusedAcquire(binding); // First worker owns STARTING even before createSocket returns.
                binding.invalidate();
                refusedAcquire(binding);
                check(foreground.choose(binding) == null && !foreground.connect(selection));
            } finally { release.countDown(); }
            drain(lane);
            check(returned.isClosed() && states.get(states.size() - 1).stage() == ForegroundLibrary.Stage.UNAVAILABLE);
        }
    }

    private static void refusedAcquire(DirectLocalSession.Binding binding) throws Exception {
        try (var unexpected = binding.acquire()) {
            throw new AssertionError("Selected transport was not refused: " + unexpected.socket().isClosed());
        } catch (IOException expected) { /* Closed or occupied generation. */ }
    }

    private static void closeTransport(DirectLocalSession.Binding.Transport held) { held.close(); }

    private void foregroundNetworkCloseRace() throws Exception {
        var entered = new CountDownLatch(1);
        var release = new CountDownLatch(1);
        var calls = new java.util.concurrent.atomic.AtomicInteger();
        var raw = new Socket() {
            @Override public void close() throws IOException {
                calls.incrementAndGet();
                entered.countDown();
                try { if (!release.await(3, TimeUnit.SECONDS)) throw new IOException("Close test deadline"); }
                catch (InterruptedException failure) { Thread.currentThread().interrupt(); throw new IOException(failure); }
                super.close();
            }
        };
        var network = new SocketFactory() {
            @Override public Socket createSocket() { return raw; }
            @Override public Socket createSocket(String host, int port) { throw new AssertionError(); }
            @Override public Socket createSocket(String host, int port, InetAddress local, int localPort) { throw new AssertionError(); }
            @Override public Socket createSocket(InetAddress host, int port) { throw new AssertionError(); }
            @Override public Socket createSocket(InetAddress host, int port, InetAddress local, int localPort) { throw new AssertionError(); }
        };
        var binding = DirectLocalSession.Binding.revocable(network, InetAddress.getByName("127.0.0.1"));
        try (var held = binding.acquire()) {
            var close = new FutureTask<Void>(() -> { closeTransport(held); return null; });
            var worker = new Thread(close); worker.setDaemon(true); worker.start();
            try {
                check(entered.await(3, TimeUnit.SECONDS));
                refusedAcquire(binding); // Do not release the reservation during physical close.
                binding.invalidate();
                check(!binding.valid() && calls.get() == 1);
                refusedAcquire(binding);
            } finally { release.countDown(); }
            close.get(4, TimeUnit.SECONDS);
        }
        check(raw.isClosed() && calls.get() == 1);
    }

    private void foregroundNetworkRetryWait() throws Exception {
        var loopback = InetAddress.getByName("127.0.0.1");
        var binding = DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), loopback);
        var lane = new ArrayBlockingQueue<Runnable>(1);
        var states = new ArrayList<ForegroundLibrary.State>();
        try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 1, loopback)) {
            listener.setSoTimeout(4000);
            var sent = new CountDownLatch(1);
            var peer = new FutureTask<Void>(() -> {
                try (var socket = listener.accept()) {
                    pairingBody(socket);
                    socket.getOutputStream().write("HTTP/1.1 503 Unavailable\r\nRetry-After: 30\r\nContent-Length: 0\r\n\r\n".getBytes(StandardCharsets.US_ASCII));
                    socket.getOutputStream().flush();
                    noApplicationAfterClose(socket.getInputStream()); // pairingBody sets bounded read timeout.
                    sent.countDown();
                }
                listener.setSoTimeout(250);
                try (var unexpected = listener.accept()) { check(!unexpected.isConnected()); }
                catch (SocketTimeoutException expected) { return null; }
                throw new AssertionError("Invalidated network retried redemption");
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            try (var foreground = new ForegroundLibrary(() -> System.nanoTime() / 1_000_000, lane::add, states::add)) {
                var selection = foreground.choose(binding);
                check(foreground.pair(selection, envelope("https://localhost:" + listener.getLocalPort())));
                check(sent.await(3, TimeUnit.SECONDS) && lane.isEmpty());
                binding.invalidate();
                drain(lane); // Bounded drain timeout is far shorter than Retry-After.
                check(states.get(states.size() - 1).stage() == ForegroundLibrary.Stage.PAIR_UNCERTAIN);
                check(!foreground.connect(selection));
            }
            peer.get(4, TimeUnit.SECONDS);
        }
    }

    private void foregroundNetworkBeforeUpgrade() throws Exception {
        var loopback = InetAddress.getByName("127.0.0.1");
        var binding = DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), loopback);
        try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 1, loopback)) {
            listener.setSoTimeout(4000);
            var peer = new FutureTask<Void>(() -> {
                try (var socket = (SSLSocket) listener.accept()) {
                    socket.setSoTimeout(4000);
                    socket.startHandshake();
                    noApplicationAfterClose(socket.getInputStream()); // No authenticated HTTP header.
                }
                return null;
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            int port = listener.getLocalPort();
            var afterPin = new CountDownLatch(1);
            try (var socket = new WatchSocket()) {
                try {
                    socket.open(binding, "localhost", "localhost:" + port, port, pin, BEARER, true, false, () -> {
                        afterPin.countDown();
                        binding.invalidate();
                    });
                    throw new AssertionError("Invalidated network upgraded");
                } catch (IOException expected) {
                    check(afterPin.getCount() == 0 && !binding.valid());
                }
            }
            peer.get(4, TimeUnit.SECONDS);
        }
    }

    private void foregroundNetworkBeforePairPost() throws Exception {
        var loopback = InetAddress.getByName("127.0.0.1");
        var binding = DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), loopback);
        var lane = new ArrayBlockingQueue<Runnable>(1);
        var states = new ArrayList<ForegroundLibrary.State>();
        try (var listener = new ServerSocket(0, 1, loopback)) {
            listener.setSoTimeout(4000);
            var hello = new CountDownLatch(1);
            var peer = new FutureTask<Void>(() -> {
                try (var socket = listener.accept()) {
                    socket.setSoTimeout(4000);
                    var in = new DataInputStream(socket.getInputStream());
                    // Witness the initial TLS handshake record without assuming
                    // a whole ClientHello fits one record. Never authenticate.
                    check(in.readUnsignedByte() == 22);
                    in.readUnsignedShort();
                    int count = in.readUnsignedShort();
                    check(count > 0 && count < 16384 && in.readNBytes(count).length == count);
                    hello.countDown();
                    try {
                        for (int record = 0; record < 8; record++) {
                            int kind = in.read();
                            if (kind == -1) return null;
                            check(kind == 22); // Any protected application record is a failure.
                            in.readUnsignedShort();
                            count = in.readUnsignedShort();
                            check(count > 0 && count < 16384);
                            in.skipNBytes(count);
                        }
                        throw new AssertionError("Unauthenticated transport did not close");
                    } catch (EOFException closed) { return null; }
                    catch (SocketException closed) { if (!connectionReset(closed)) throw closed; }
                }
                return null;
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            try (var foreground = new ForegroundLibrary(() -> System.nanoTime() / 1_000_000, lane::add, states::add)) {
                var selection = foreground.choose(binding);
                check(foreground.pair(selection, envelope("https://localhost:" + listener.getLocalPort())));
                check(hello.await(3, TimeUnit.SECONDS));
                binding.invalidate();
                drain(lane);
                check(states.get(states.size() - 1).stage() == ForegroundLibrary.Stage.UNAVAILABLE);
            }
            peer.get(4, TimeUnit.SECONDS);
        }
    }

    private void foregroundQueuedLive() throws Exception {
        var loopback = InetAddress.getByName("127.0.0.1");
        var binding = DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), loopback);
        var lane = new ArrayBlockingQueue<Runnable>(1);
        var states = new ArrayList<ForegroundLibrary.State>();
        var requestHeld = new CountDownLatch(1);
        var release = new CountDownLatch(1);
        try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 2, loopback)) {
            listener.setSoTimeout(4000);
            var peer = new FutureTask<Void>(() -> {
                try (var socket = listener.accept()) {
                    pairingBody(socket);
                    pairingReceipt(socket, ",\"engineInstance\":\"" + A + "\"");
                }
                try (var socket = listener.accept()) {
                    socket.setSoTimeout(4000);
                    accept(socket, headers(socket, false), "");
                    send(socket, libraryHello(A));
                    request(socket, 1, "engine.capabilities");
                    requestHeld.countDown();
                    check(release.await(3, TimeUnit.SECONDS));
                    result(socket, 1, libraryCapabilities(A, true));
                    noApplicationAfterClose(socket.getInputStream());
                }
                return null;
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            try (var foreground = new ForegroundLibrary(() -> System.nanoTime() / 1_000_000, lane::add, states::add)) {
                var selection = foreground.choose(binding);
                check(foreground.pair(selection, envelope("https://localhost:" + listener.getLocalPort())));
                drain(lane);
                check(foreground.connect(selection) && requestHeld.await(3, TimeUnit.SECONDS));
                for (Runnable next; (next = lane.poll()) != null;) next.run();
                release.countDown();
                var live = lane.poll(3, TimeUnit.SECONDS);
                check(live != null);
                binding.invalidate();
                live.run();
                check(states.stream().noneMatch(state -> state.view() != null || state.stage() == ForegroundLibrary.Stage.LIVE));
                check(foreground.choose(binding) == null);
            }
            peer.get(4, TimeUnit.SECONDS);
        }
    }

    private void foregroundRetirement(boolean holdSetup) throws Exception {
        var lane = new ArrayBlockingQueue<Runnable>(1);
        var states = new ArrayList<ForegroundLibrary.State>();
        var held = new CountDownLatch(1);
        var reply = new CountDownLatch(1);
        var loopback = InetAddress.getByName("127.0.0.1");
        try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 2, loopback)) {
            listener.setSoTimeout(4000);
            var peer = new FutureTask<Void>(() -> {
                try (var socket = listener.accept()) {
                    pairingBody(socket);
                    pairingReceipt(socket, ",\"engineInstance\":\"" + A + "\"");
                }
                try (var socket = listener.accept()) {
                    socket.setSoTimeout(4000);
                    accept(socket, headers(socket, false), "");
                    send(socket, libraryHello(A));
                    request(socket, 1, "engine.capabilities");
                    if (!holdSetup) {
                        result(socket, 1, libraryCapabilities(A, true));
                        request(socket, 2, "library.providers");
                    }
                    held.countDown();
                    if (!holdSetup) {
                        check(reply.await(3, TimeUnit.SECONDS));
                        result(socket, 2, "{\"providers\":[]}");
                    }
                    noApplicationAfterClose(socket.getInputStream());
                }
                return null;
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            var binding = DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), loopback);
            try (var foreground = new ForegroundLibrary(() -> System.nanoTime() / 1_000_000, lane::add, states::add)) {
                var selection = foreground.choose(binding);
                check(foreground.pair(selection, envelope("https://localhost:" + listener.getLocalPort())));
                drain(lane);
                check(states.get(states.size() - 1).stage() == ForegroundLibrary.Stage.PAIRED);
                check(foreground.connect(selection));
                if (holdSetup) {
                    check(held.await(3, TimeUnit.SECONDS));
                    check(foreground.lost(selection));
                    check(states.stream().noneMatch(state -> state.view() != null));
                } else {
                    while (states.get(states.size() - 1).stage() != ForegroundLibrary.Stage.LIVE) drain(lane);
                    var view = states.get(states.size() - 1).view();
                    // Flush the direct mailbox before the peer releases the result; the next
                    // scheduled drain is then the successful read, not a setup event.
                    check(foreground.providers(view, result -> { throw new AssertionError("Retired success delivered"); }));
                    check(held.await(3, TimeUnit.SECONDS));
                    check(!foreground.providers(view, result -> { throw new AssertionError("Duplicate read delivered"); }));
                    for (Runnable next; (next = lane.poll()) != null;) next.run();
                    reply.countDown();
                    var completion = lane.poll(3, TimeUnit.SECONDS);
                    check(completion != null);
                    binding.invalidate(); // Intentionally no presentation-lane lost before the queued success.
                    check(!foreground.providers(view, result -> { throw new AssertionError("Dead binding read delivered"); }));
                    completion.run();
                    check(!foreground.providers(view, result -> { throw new AssertionError("Stale read delivered"); }));
                    check(foreground.lost(selection)); // Clear the existing projection before delivering terminal mailbox work.
                    check(states.get(states.size() - 1).view() == null);
                }
                check(states.get(states.size() - 1).stage() == ForegroundLibrary.Stage.UNAVAILABLE);
                check(!foreground.connect(selection));
            }
            peer.get(4, TimeUnit.SECONDS);
        }
    }

    private void pairingReceiptInstance() throws Exception {
        String field = ",\"engineInstance\":";
        String valid = field + "\"" + A + "\"";
        for (String extension : List.of("", field + "null", field + "123", field + "\"short\"",
                field + "\"" + "A".repeat(21) + "B\"", valid + valid)) {
            try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 2, InetAddress.getByName("127.0.0.1"))) {
                listener.setSoTimeout(4000);
                var peer = new FutureTask<Void>(() -> {
                    try (var socket = listener.accept()) {
                        pairingBody(socket);
                        pairingReceipt(socket, extension);
                    }
                    return null;
                });
                var thread = new Thread(peer); thread.setDaemon(true); thread.start();
                byte[] envelope = ("{\"version\":1,\"origin\":\"https://localhost:" + listener.getLocalPort() +
                        "\",\"spkiSha256\":\"" + pin + "\",\"grant\":\"" + BEARER + "\"}").getBytes(StandardCharsets.US_ASCII);
                var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
                try (var client = new PairingClient(binding)) {
                    try {
                        var receipt = client.redeemTrustedEnvelope(envelope);
                        check(extension.isEmpty() && receipt.engineInstance == null);
                    }
                    catch (PairingClient.Failure refused) { check(!extension.isEmpty() && refused.outcome == PairingClient.Failure.Outcome.UNCERTAIN); }
                }
                peer.get(3, TimeUnit.SECONDS);
            }
        }
    }

    private static byte[] pairingBody(Socket socket) throws IOException {
        return pairingBody(socket, "localhost:" + socket.getLocalPort());
    }

    private static byte[] pairingBody(Socket socket, String authority) throws IOException {
        socket.setSoTimeout(4000);
        var in = socket.getInputStream();
        var head = new StringBuilder();
        while (!head.toString().endsWith("\r\n\r\n")) {
            int octet = in.read();
            check(octet >= 0 && head.length() < 512);
            head.append((char) octet);
        }
        check(head.toString().startsWith("POST /v1/pairing HTTP/1.1\r\nHost: " + authority + "\r\n") && !head.toString().contains("Authorization"));
        int length = Integer.parseInt(head.toString().split("Content-Length: ")[1].trim());
        check(length > 0 && length < 256);
        byte[] body = in.readNBytes(length);
        var json = WatchJson.parse(new String(body, StandardCharsets.US_ASCII));
        check(json.keySet().equals(Set.of("grant", "retryNonce")) && BEARER.equals(json.get("grant")) &&
                WatchJson.string(json.get("retryNonce"), "[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]").length() == 43);
        return body;
    }

    private void pairingTruncatedStatuses() throws Exception {
        for (String status : List.of("403 Forbidden", "429 Too Many Requests", "503 Unavailable", "302 Found", "429 Missing Hint", "503 Malformed Hint")) {
            try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 2, InetAddress.getByName("127.0.0.1"))) {
                listener.setSoTimeout(4000);
                var peer = new FutureTask<Void>(() -> {
                    try (var socket = listener.accept()) {
                        pairingBody(socket);
                        String response = "HTTP/1.1 " + status + "\r\n" +
                                (status.endsWith("Missing Hint") ? "Content-Length: 0\r\n\r\n" :
                                status.endsWith("Malformed Hint") ? "Retry-After: bad\r\nContent-Length: 0\r\n\r\n" :
                                "Retry-After: 600");
                        socket.getOutputStream().write(response.getBytes(StandardCharsets.US_ASCII));
                        socket.getOutputStream().flush();
                    }
                    listener.setSoTimeout(1600);
                    try (var unexpected = listener.accept()) { throw new AssertionError("Retry after truncated status: " + unexpected.isConnected()); }
                    catch (SocketTimeoutException expected) { return null; }
                });
                var thread = new Thread(peer); thread.setDaemon(true); thread.start();
                byte[] envelope = ("{\"version\":1,\"origin\":\"https://localhost:" + listener.getLocalPort() +
                        "\",\"spkiSha256\":\"" + pin + "\",\"grant\":\"" + BEARER + "\"}").getBytes(StandardCharsets.US_ASCII);
                var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
                try (var client = new PairingClient(binding)) {
                    try { client.redeemTrustedEnvelope(envelope); throw new AssertionError("Truncated response accepted"); }
                    catch (PairingClient.Failure refused) {
                        check(refused.outcome == (status.startsWith("403") ? PairingClient.Failure.Outcome.DENIED : PairingClient.Failure.Outcome.UNCERTAIN));
                    }
                }
                peer.get(3, TimeUnit.SECONDS);
            }
        }
    }

    private void localOriginParity() throws Exception {
        var loopback = InetAddress.getByAddress(new byte[]{127, 0, 0, 1});
        var dns = LocalOrigin.parse(URI.create("https://localhost"));
        check(dns.port() == 443 && "localhost".equals(dns.authority()) && dns.uri().getPort() == -1);
        for (String invalid : List.of("https://localhost:443", "http://localhost", "https://localhost:0",
                "https://localhost:00444", "https://localhost:65536", "https://LOCALHOST", "https://localhost.",
                "https://xn--example", "https://localhost/", "https://localhost?x", "https://localhost#x", "https://u@localhost",
                "https://127.00.0.1", "https://127.1", "https://0x7f.0.0.1", "https://0x7f000001", "https://8.8.8.8",
                "https://[0:0:0:0:0:0:0:1]", "https://[::ffff:127.0.0.1]", "https://[fe80::1%1]", "https://[fe80::1]")) {
            invalidLocal(() -> LocalOrigin.parse(URI.create(invalid)));
        }
        var ip = LocalOrigin.parse(URI.create("https://127.0.0.1:8443"));
        ip.requireAddress(loopback);
        check(ip.port() == 8443 && ip.authority().equals("127.0.0.1:8443"));
        for (byte[] local : List.of(new byte[]{10, 0, 0, 1}, new byte[]{(byte)172, 16, 0, 1},
                new byte[]{(byte)172, 31, 0, 1}, new byte[]{(byte)192, (byte)168, 0, 1},
                new byte[]{(byte)169, (byte)254, 0, 1})) dns.requireAddress(InetAddress.getByAddress(local));
        for (byte[] nonlocal : List.of(new byte[]{(byte)172, 15, 0, 1}, new byte[]{(byte)172, 32, 0, 1},
                new byte[]{8, 8, 8, 8}, new byte[]{0, 0, 0, 0}, new byte[]{(byte)224, 0, 0, 1}))
            invalidLocal(() -> dns.requireAddress(InetAddress.getByAddress(nonlocal)));
        byte[] link = new byte[16]; link[0] = (byte)0xfe; link[1] = (byte)0x80; link[15] = 1;
        dns.requireAddress(Inet6Address.getByAddress(null, link, 3));
        invalidLocal(() -> dns.requireAddress(Inet6Address.getByAddress(null, link, 0)));
        byte[] ula = new byte[16]; ula[0] = (byte)0xfd; ula[15] = 1;
        LocalOrigin.parse(URI.create("https://[fd00::1]")).requireAddress(Inet6Address.getByAddress(null, ula, 0));
        invalidLocal(() -> dns.requireAddress(Inet6Address.getByAddress(null, ula, 3)));

        var noSocket = new MappingFactory(loopback, -1);
        try (var owner = new DirectLocalSession(() -> 0L)) {
            var authority = owner.acceptTrustedPairing(null, ip.uri(), pin, BEARER, "engine");
            var valid = new DirectLocalSession.Binding(noSocket, loopback);
            var selection = owner.selectNetwork(authority, null, valid);
            var mismatch = new DirectLocalSession.Binding(noSocket, InetAddress.getByAddress(new byte[]{127, 0, 0, 2}));
            invalidLocal(() -> owner.selectNetwork(authority, selection, mismatch));
            check(owner.selectNetwork(authority, selection, valid) != null && noSocket.created == 0);
            try (var pairing = new PairingClient(mismatch)) {
                try { pairing.redeemTrustedEnvelope(envelope(ip.uri().toString())); throw new AssertionError(); }
                catch (PairingClient.Failure refused) { check(refused.outcome == PairingClient.Failure.Outcome.UNAVAILABLE); }
            }
            check(noSocket.created == 0);
        }

        // Test-only factory confirms the intended destination before mapping 443 to an
        // unprivileged loopback listener. TLS and raw Host are exercised unchanged.
        try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 1, loopback)) {
            listener.setSoTimeout(3500);
            var peer = new FutureTask<Void>(() -> {
                try (var socket = listener.accept()) {
                    pairingBody(socket, "localhost");
                    String response = "{\"controllerId\":\"c\",\"accessToken\":\"" + BEARER +
                            "\",\"tokenType\":\"Bearer\",\"expiresAtUnixSeconds\":123,\"permission\":\"read\"}";
                    socket.getOutputStream().write(("HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: " +
                            response.length() + "\r\n\r\n" + response).getBytes(StandardCharsets.US_ASCII));
                    socket.getOutputStream().flush();
                }
                return null;
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            var mapped = new MappingFactory(loopback, listener.getLocalPort());
            try (var pairing = new PairingClient(new DirectLocalSession.Binding(mapped, loopback))) {
                check(pairing.redeemTrustedEnvelope(envelope(dns.uri().toString())).origin.toString().equals("https://localhost"));
                check(mapped.created == 1);
            }
            peer.get(5, TimeUnit.SECONDS);
        }
        exchange((socket, headers) -> {
            check("localhost".equals(headers.get("Host")));
            accept(socket, headers, "Cassist-Session-Watch: 1\r\n");
            send(socket, HELLO); request(socket, 1, "engine.capabilities"); result(socket, 1, CAP);
            request(socket, 2, "session.watch"); result(socket, 2, initial(A, "{\"scope\":\"list\",\"sessions\":{\"sessionIds\":[]}}")); ack(socket, A, 0);
            check(socket.getInputStream().read() == -1);
        }, (unused, port) -> {
            var mapped = new MappingFactory(loopback, port);
            try (var owner = new DirectLocalSession(() -> System.nanoTime()/1_000_000)) {
                var authority = owner.acceptTrustedPairing(null, dns.uri(), pin, BEARER, "engine");
                var selection = owner.selectNetwork(authority, null, new DirectLocalSession.Binding(mapped, loopback));
                check(owner.connect(selection, null).get(3, TimeUnit.SECONDS).sessions().isEmpty());
                check(mapped.created == 1);
            }
        });
    }

    private byte[] envelope(String origin) {
        return ("{\"version\":1,\"origin\":\"" + origin + "\",\"spkiSha256\":\"" + pin + "\",\"grant\":\"" + BEARER + "\"}")
                .getBytes(StandardCharsets.US_ASCII);
    }

    private static void invalidLocal(Action work) throws Exception {
        try { work.run(); throw new AssertionError("Invalid local admission accepted"); }
        catch (IllegalArgumentException expected) { }
    }

    private static final class MappingFactory extends SocketFactory {
        final InetAddress expected;
        final int mapped;
        volatile int created;
        MappingFactory(InetAddress expected, int mapped) { this.expected = expected; this.mapped = mapped; }
        @Override public Socket createSocket() {
            created++;
            check(mapped > 0);
            return new Socket() {
                @Override public void connect(SocketAddress endpoint, int timeout) throws IOException {
                    check(endpoint instanceof InetSocketAddress address && address.getPort() == 443 && expected.equals(address.getAddress()));
                    super.connect(new InetSocketAddress(expected, mapped), timeout);
                }
            };
        }
        @Override public Socket createSocket(String host, int port) { throw new AssertionError(); }
        @Override public Socket createSocket(String host, int port, InetAddress local, int localPort) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress host, int port) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress host, int port, InetAddress local, int localPort) { throw new AssertionError(); }
    }

    private void composedIdleAndRetirement() throws Exception {
        var idle = new CountDownLatch(1);
        var clock = new java.util.concurrent.atomic.AtomicLong(100);
        String playing = DETAIL.replace("\"stopped\"", "\"playing\"")
                .replace("\"activeEntryId\":null", "\"activeEntryId\":\"entry\"")
                .replace("\"contentGeneration\":null", "\"contentGeneration\":\"generation\"")
                .replace("\"queue\":[]", "\"queue\":[{\"id\":\"entry\",\"sourceId\":\"source\"}]")
                .replace("{\"state\":\"unknown\"}", "{\"state\":\"observed\",\"contentGeneration\":\"generation\","
                        + "\"observationAgeMs\":0,\"programme\":{\"timelineId\":\"timeline\",\"sampleRateHz\":48000,"
                        + "\"fromFrameInclusive\":\"0\",\"throughFrameExclusive\":\"1\"},"
                        + "\"sourceCheckpoint\":{\"nextSourceFrame\":\"96000\",\"sampleRateHz\":48000}}");
        exchange((socket, headers) -> {
            accept(socket, headers, "Cassist-Session-Watch: 1\r\n");
            send(socket, HELLO); request(socket, 1, "engine.capabilities"); result(socket, 1, CAP);
            request(socket, 2, "session.watch"); result(socket, 2, initial(A, "{\"scope\":\"list\",\"sessions\":{\"sessionIds\":[\"id\"]}}"));
            ack(socket, A, 0);
            request(socket, 3, "session.watch"); result(socket, 3, initial(B, playing)); ack(socket, B, 0);
            socket.setSoTimeout(300);
            try { read(socket); throw new AssertionError("Composed owner emitted idle traffic"); }
            catch (SocketTimeoutException expected) { idle.countDown(); }
            socket.setSoTimeout(3000);
            // Physical close, not just a change to the visible route.
            check(socket.getInputStream().read() == -1);
        }, (unused, port) -> {
            try (var owner = new DirectLocalSession(clock::get)) {
                var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
                var authority = owner.acceptTrustedPairing(null, URI.create("https://localhost:" + port), pin, BEARER, "engine");
                var selected = owner.selectNetwork(authority, null, binding);
                var view = owner.connect(selected, "id").get(3, TimeUnit.SECONDS);
                check(Long.valueOf(2).equals(owner.observedSeconds(view)));
                clock.set(2100);
                check(owner.observedSeconds(view) == null && idle.await(2, TimeUnit.SECONDS));
                owner.networkLost(selected);
                check(owner.view() == null && owner.observedSeconds(view) == null);
            }
        });
        var blocked = new CountDownLatch(1);
        exchange((socket, headers) -> {
            accept(socket, headers, "Cassist-Session-Watch: 1\r\n");
            send(socket, HELLO); request(socket, 1, "engine.capabilities"); result(socket, 1, CAP);
            request(socket, 2, "session.watch"); blocked.countDown();
            check(socket.getInputStream().read() == -1);
        }, (unused, port) -> {
            try (var owner = new DirectLocalSession(clock::get)) {
                var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
                var authority = owner.acceptTrustedPairing(null, URI.create("https://localhost:" + port), pin, BEARER, "engine");
                var stale = owner.selectNetwork(authority, null, binding);
                var selected = owner.selectNetwork(authority, stale, binding);
                var pending = owner.connect(selected, "id");
                check(blocked.await(2, TimeUnit.SECONDS) && owner.view() == null);
                check(owner.networkLost(stale) == null && owner.selectNetwork(authority, stale, binding) == null);
                try { owner.connect(stale, "id").get(2, TimeUnit.SECONDS); throw new AssertionError("Stale intent started"); }
                catch (ExecutionException expected) { check(expected.getCause() instanceof IOException); }
                check(!pending.isDone());
                check(owner.networkLost(selected) != null);
                try { pending.get(2, TimeUnit.SECONDS); throw new AssertionError("Retired setup published"); }
                catch (ExecutionException expected) { check(expected.getCause() instanceof IOException); }
                check(owner.view() == null);
            }
        });
    }

    private void composedEvents() throws Exception {
        var lane = new LinkedBlockingQueue<Runnable>(1);
        var delivered = new ArrayList<DirectLocalSession.Event>();
        var setup = new CountDownLatch(1);
        var allowReady = new CountDownLatch(1);
        var next = new CountDownLatch(1);
        var terminate = new CountDownLatch(1);
        exchange((socket, headers) -> {
            accept(socket, headers, "Cassist-Session-Watch: 1\r\n");
            send(socket, HELLO); request(socket, 1, "engine.capabilities");
            setup.countDown();
            check(allowReady.await(3, TimeUnit.SECONDS));
            result(socket, 1, CAP);
            request(socket, 2, "session.watch"); result(socket, 2, initial(A, "{\"scope\":\"list\",\"sessions\":{\"sessionIds\":[\"id\"]}}"));
            ack(socket, A, 0);
            request(socket, 3, "session.watch"); result(socket, 3, initial(B, DETAIL)); ack(socket, B, 0);
            check(next.await(3, TimeUnit.SECONDS));
            send(socket, event(1)); ack(socket, B, 1);
            check(terminate.await(3, TimeUnit.SECONDS));
            send(socket, "{\"type\":\"watchEnd\",\"watchId\":\"" + B + "\",\"code\":\"resync_required\"}");
            check(socket.getInputStream().read() == -1);
        }, (unused, port) -> {
            try (var owner = new DirectLocalSession(() -> System.nanoTime()/1_000_000, lane::offer)) {
                var subscription = owner.attach(delivered::add);
                drain(lane);
                check(delivered.get(0).stage() == DirectLocalSession.Stage.IDLE);
                var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
                var authority = owner.acceptTrustedPairing(null, URI.create("https://localhost:" + port), pin, BEARER, "engine");
                var selection = owner.selectNetwork(authority, null, binding);
                var ready = owner.connect(selection, "id");
                check(setup.await(3, TimeUnit.SECONDS));
                drain(lane);
                check(delivered.get(delivered.size()-1).stage() == DirectLocalSession.Stage.CONNECTING && owner.view() == null);
                allowReady.countDown();
                var initial = ready.get(3, TimeUnit.SECONDS);
                drain(lane);
                check(delivered.get(delivered.size()-1).view() == initial);
                next.countDown();
                drain(lane);
                var updated = delivered.get(delivered.size()-1).view();
                check(updated != null && updated != initial && updated == owner.view());
                terminate.countDown();
                drain(lane);
                var loss = delivered.get(delivered.size()-1);
                check(loss.stage() == DirectLocalSession.Stage.UNAVAILABLE && loss.view() == null && owner.view() == null);
                check(owner.edit(updated, "row", null, true).get().equals(QueueCommand.UNSENT));
                owner.detach(subscription);
                var replacement = new ArrayList<DirectLocalSession.Event>();
                owner.attach(replacement::add);
                drain(lane);
                check(replacement.size() == 1 && replacement.get(0).view() == null);
            }
        });
        exchange((socket, headers) -> {
            accept(socket, headers, "");
            send(socket, HELLO); request(socket, 1, "engine.capabilities");
            result(socket, 1, CAP.replace("\"sessionWatch\":\"available\"", "\"providerLibrary\":\"available\""));
            check(socket.getInputStream().read() == -1);
        }, (unused, port) -> {
            try (var owner = new DirectLocalSession(() -> System.nanoTime()/1_000_000, lane::offer)) {
                owner.attach(delivered::add);
                var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
                var authority = owner.acceptTrustedPairing(null, URI.create("https://localhost:" + port), pin, BEARER, "engine");
                var selection = owner.selectNetwork(authority, null, binding);
                try { owner.connect(selection, null).get(3, TimeUnit.SECONDS); throw new AssertionError("Library-only faked a session snapshot"); }
                catch (ExecutionException expected) { check(expected.getCause() instanceof IOException); }
                drain(lane);
                var loss = delivered.get(delivered.size()-1);
                check(loss.stage() == DirectLocalSession.Stage.UNSUPPORTED && loss.view() == null);
            }
        });
    }

    private void composedUncertainty(boolean conflict) throws Exception {
        var lane = new LinkedBlockingQueue<Runnable>(1);
        var delivered = new ArrayList<DirectLocalSession.Event>();
        var sent = new CountDownLatch(1);
        var disconnect = new CountDownLatch(1);
        var capabilities = CAP.replace("\"permission\":\"read\"", "\"permission\":\"control\"")
                .replace("\"queueEditing\":\"unsupported\"", "\"queueEditing\":\"available\",\"sessionCommands\":\"available\"");
        var detail = DETAIL.replace("\"queue\":[]", "\"queue\":[{\"id\":\"row\",\"sourceId\":\"source\"}],\"controlAllowed\":true");
        exchange((socket, headers) -> {
            accept(socket, headers, "Cassist-Session-Watch: 1\r\nCassist-Session-Commands: 1\r\n");
            send(socket, HELLO); request(socket, 1, "engine.capabilities"); result(socket, 1, capabilities);
            request(socket, 2, "session.watch"); result(socket, 2, initial(A, "{\"scope\":\"list\",\"sessions\":{\"sessionIds\":[\"id\"]}}")); ack(socket, A, 0);
            request(socket, 3, "session.watch"); result(socket, 3, initial(B, detail)); ack(socket, B, 0);
            request(socket, 4, "session.command"); sent.countDown();
            check(disconnect.await(3, TimeUnit.SECONDS));
            if (conflict) {
                result(socket, 4, "{\"outcome\":\"rejected\",\"code\":\"idempotency_conflict\"}");
                check(socket.getInputStream().read() == -1);
            }
            // Otherwise exit without a receipt.
        }, (unused, port) -> {
            try (var owner = new DirectLocalSession(() -> System.nanoTime()/1_000_000, lane::offer)) {
                var subscription = owner.attach(delivered::add);
                var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
                var authority = owner.acceptTrustedPairing(null, URI.create("https://localhost:" + port), pin, BEARER, "engine");
                var selection = owner.selectNetwork(authority, null, binding);
                var view = owner.connect(selection, "id").get(3, TimeUnit.SECONDS);
                drain(lane);
                var command = owner.edit(view, "row", null, true);
                check(sent.await(3, TimeUnit.SECONDS));
                if (!conflict) {
                    drain(lane);
                    check(delivered.get(delivered.size()-1).queueWrites() == QueueCommand.WriteState.PENDING);
                    owner.detach(subscription);
                }
                disconnect.countDown();
                check(command.get(3, TimeUnit.SECONDS).equals(QueueCommand.UNKNOWN));
                if (conflict) {
                    // Work was enqueued when the attempt was still live. Its drain must
                    // sample the retired attempt, not deliver LIVE with its own warning.
                    drain(lane);
                    var warning = delivered.get(delivered.size()-1);
                    check(warning.view() == null && warning.queueWrites() == QueueCommand.WriteState.UNCERTAIN);
                    check(warning.stage() == DirectLocalSession.Stage.RETIRING || warning.stage() == DirectLocalSession.Stage.UNAVAILABLE);
                    owner.detach(subscription);
                }
                var recreated = new ArrayList<DirectLocalSession.Event>();
                owner.attach(recreated::add);
                // The prior subscription may have one inert wake ahead of the new one.
                drain(lane);
                if (recreated.isEmpty()) drain(lane);
                check(recreated.get(0).view() == null && recreated.get(0).queueWrites() == QueueCommand.WriteState.UNCERTAIN);
                check(!owner.acknowledgeUncertainty(view));
                owner.selectNetwork(authority, selection, binding);
                drain(lane);
                check(recreated.get(recreated.size()-1).queueWrites() == QueueCommand.WriteState.UNCERTAIN);
            }
        });
    }

    private static void drain(BlockingQueue<Runnable> lane) throws Exception {
        var work = lane.poll(3, TimeUnit.SECONDS);
        check(work != null);
        work.run();
    }

    private void roundTrip() throws Exception {
        int[] applied = {0};
        exchange((s, line) -> {
            accept(s, line, "Cassist-Session-Watch: 1\r\n");
            // PING is answered but never generated by the client. Hello is fragmented.
            frame(s, 1, HELLO.substring(0, 25).getBytes(StandardCharsets.UTF_8));
            frame(s, 137, new byte[]{7}); check(read(s).equals("\u0007"));
            frame(s, 128, HELLO.substring(25).getBytes(StandardCharsets.UTF_8));
            request(s, 1, "engine.capabilities"); result(s, 1, CAP);
            request(s, 2, "session.watch"); result(s, 2, initial(A, "{\"scope\":\"list\",\"sessions\":{\"sessionIds\":[\"id\"]}}"));
            ack(s, A, 0);
            request(s, 3, "session.watch"); result(s, 3, initial(B, DETAIL));
            ack(s, B, 0);
            s.setSoTimeout(300);
            try { read(s); throw new AssertionError("Unexpected idle traffic"); } catch (SocketTimeoutException expected) { }
            s.setSoTimeout(3000);
            send(s, event(1)); ack(s, B, 1);
            send(s, event(1)); // Duplicate must not get a second ACK, and a gap terminates.
            send(s, event(3)); check(s.getInputStream().read() == -1);
        }, (socket, port) -> {
            boolean echo = open(socket, port, "localhost", pin);
            var watch = new SessionWatch(socket, () -> System.nanoTime() / 1_000_000, new SessionWatch.Consumer() {
                public String sessions(List<String> ids) { check(ids.equals(List.of("id"))); return "id"; }
                public void detail(SessionWatch.Detail value) { check(value.state().equals("stopped")); applied[0]++; }
            });
            reject(() -> watch.run(echo, "engine", i -> check(i.equals("engine"))));
        });
        check(applied[0] == 2);
    }

    private void unsupported() throws Exception {
        exchange((s, line) -> {
            accept(s, line, ""); send(s, HELLO); request(s, 1, "engine.capabilities"); result(s, 1, CAP);
            check(s.getInputStream().read() == -1);
        }, (socket, port) -> {
            boolean echo = open(socket, port, "localhost", pin); check(!echo);
            var watch = new SessionWatch(socket, () -> System.nanoTime() / 1_000_000, new SessionWatch.Consumer() {
                public String sessions(List<String> ids) { throw new AssertionError(); }
                public void detail(SessionWatch.Detail value) { throw new AssertionError(); }
            });
            try { watch.run(false, null, i -> {}); throw new AssertionError(); }
            catch (SessionWatch.End end) { check(end.code.equals("capability_unsupported")); }
        });
    }

    private void badUpgrade() throws Exception {
        for (String bad : List.of("Sec-WebSocket-Extensions: permessage-deflate\r\n", "Cassist-Session-Watch: 1\r\nCassist-Session-Watch: 1\r\n", "Set-Cookie: n=x\r\n",
                "Cassist-Library-Audio-Detail: 1\r\ncassist-library-audio-detail: 1\r\n", "Cassist-Library-Audio-Detail: 2\r\n", "Cassist-Library-Audio-Detail: 1, 1\r\n"))
            exchange((s, line) -> accept(s, line, bad), (socket, port) -> reject(() -> open(socket, port, "localhost", pin)));
        exchange((s, line) -> {s.getOutputStream().write("HTTP/1.1 302 Found\r\nLocation: https://example.invalid\r\n\r\n".getBytes(StandardCharsets.US_ASCII));},
                (socket, port) -> reject(() -> open(socket, port, "localhost", pin)));
    }

    private void detailNegotiation() throws Exception {
        exchange((s, headers) -> {
            check("1".equals(headers.get("Cassist-Library-Audio-Detail")));
            accept(s, headers, "cassist-library-audio-detail: 1\r\n");
            check(s.getInputStream().read() == -1);
        }, (socket, port) -> { check(!open(socket, port, "localhost", pin)); check(socket.audioDetailEcho()); });
        exchange((s, headers) -> {
            check(!headers.containsKey("Cassist-Library-Audio-Detail"));
            accept(s, headers, "Cassist-Library-Audio-Detail: 1\r\n");
        }, (socket, port) -> reject(() -> socket.open(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"),
                "localhost", "localhost:"+port, port, pin, BEARER, false)));
    }

    private void badFrame() throws Exception {
        for (byte[] bad : List.of(new byte[]{(byte)0xc1, 0}, new byte[]{(byte)0x81, (byte)0x80}, new byte[]{(byte)0x82, 0},
                new byte[]{(byte)0x81, 2, (byte)0xc0, (byte)0xaf}, new byte[]{(byte)0x81, 127, 0, 0, 0, 0, 0, 2, 0, 0}))
            exchange((s, line) -> {accept(s, line, ""); s.getOutputStream().write(bad); read(s);},
                    (socket, port) -> {open(socket, port, "localhost", pin); reject(socket::read);});
    }

    private void badIdentity() throws Exception {
        for (boolean wrongPin : List.of(true, false)) {
            exchange((s, line) -> check(line == null), (socket, port) -> reject(() -> open(socket, port,
                    wrongPin ? "localhost" : "not-localhost.invalid", wrongPin ? BEARER : pin)));
        }
    }

    @FunctionalInterface interface Server { void run(Socket socket, Map<String,String> headers) throws Exception; }
    @FunctionalInterface interface Client { void run(WatchSocket socket, int port) throws Exception; }
    @FunctionalInterface interface Action { void run() throws Exception; }
    private static void reject(Action work) throws Exception {
        try { work.run(); throw new AssertionError("Expected rejection"); } catch (IOException expected) { }
    }

    private void exchange(Server fixture, Client production) throws Exception {
        try (SSLServerSocket server = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))) {
            var task = new FutureTask<Void>(() -> {
                try (Socket socket = server.accept()) {
                    socket.setSoTimeout(3000);
                    Map<String,String> headers;
                    try { headers = headers(socket); } catch (SSLException | SocketException denied) { headers = null; }
                    fixture.run(socket, headers); return null;
                }
            });
            Thread thread = new Thread(task); thread.setDaemon(true); thread.start();
            try (WatchSocket socket = new WatchSocket()) { production.run(socket, server.getLocalPort()); }
            task.get(5, TimeUnit.SECONDS);
        }
    }

    private static boolean open(WatchSocket socket, int port, String host, String pin) throws Exception {
        return socket.open(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"), host, host + ":" + port, port, pin, BEARER);
    }

    private static Map<String,String> headers(Socket socket) throws IOException { return headers(socket, true); }

    private static Map<String,String> headers(Socket socket, boolean watch) throws IOException {
        BufferedReader reader = new BufferedReader(new InputStreamReader(socket.getInputStream(), StandardCharsets.US_ASCII));
        String first = reader.readLine(); if (first == null) return null;
        check(first.equals("GET /v1/app HTTP/1.1"));
        Map<String,String> headers = new HashMap<>();
        for (String line; !(line = reader.readLine()).isEmpty();) {
            int colon = line.indexOf(':'); check(headers.put(line.substring(0, colon), line.substring(colon+1).trim()) == null);
        }
        check(headers.get("Authorization").equals("Bearer " + BEARER));
        check(headers.get("Sec-WebSocket-Protocol").equals("cassist.app.v1"));
        if (watch) check("1".equals(headers.get("Cassist-Session-Watch")));
        else check(!headers.containsKey("Cassist-Session-Watch") && !headers.containsKey("Cassist-Session-Commands"));
        check(!headers.containsKey("Sec-WebSocket-Extensions") && !headers.containsKey("Cookie") && !headers.containsKey("Origin"));
        return headers;
    }

    private void libraryOnlyOwner() throws Exception {
        var quiet = new CountDownLatch(1);
        var firstAction = new CountDownLatch(1);
        var holdingRoots = new CountDownLatch(1);
        var noReconnect = new CountDownLatch(1);
        var lane = new LinkedBlockingQueue<Runnable>(1);
        var delivered = new ArrayList<DirectLocalSession.LibraryEvent>();
        InetAddress loopback = InetAddress.getByName("127.0.0.1");
        try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 2, loopback)) {
            listener.setSoTimeout(4000);
            int port = listener.getLocalPort();
            String origin = "https://localhost:" + port;
            var peer = new FutureTask<Void>(() -> {
                try (var socket = listener.accept()) {
                    pairingBody(socket);
                    pairingReceipt(socket, ",\"engineInstance\":\"" + A + "\"");
                }
                try (var socket = listener.accept()) {
                    socket.setSoTimeout(4000);
                    accept(socket, headers(socket, false), "");
                    send(socket, libraryHello(A));
                    request(socket, 1, "engine.capabilities");
                    result(socket, 1, libraryCapabilities(A, true));
                    socket.setSoTimeout(200);
                    try { socket.getInputStream().read(); throw new AssertionError("Library sent before explicit action"); }
                    catch (SocketTimeoutException expected) { quiet.countDown(); }
                    socket.setSoTimeout(4000);
                    check(firstAction.await(3, TimeUnit.SECONDS));
                    request(socket, 2, "library.providers");
                    send(socket, "{\"type\":\"error\",\"id\":2,\"code\":\"forbidden\"}");
                    request(socket, 3, "library.providers");
                    result(socket, 3, "{\"providers\":[{\"id\":\"" + A + "\",\"kind\":\"emby\",\"label\":\"Sample\",\"features\":{" +
                            "\"browse\":\"available\",\"search\":\"unsupported\",\"continueListening\":\"unsupported\",\"artwork\":\"unsupported\",\"resolve\":\"unsupported\"}}]}");
                    request(socket, 4, "library.roots");
                    holdingRoots.countDown();
                    check(socket.getInputStream().read() == -1);
                }
                listener.setSoTimeout(250);
                try (var unexpected = listener.accept()) { check(!unexpected.isConnected()); }
                catch (SocketTimeoutException expected) { noReconnect.countDown(); }
                listener.setSoTimeout(4000);
                try (var socket = listener.accept()) {
                    socket.setSoTimeout(4000);
                    accept(socket, headers(socket, false), "");
                    send(socket, libraryHello(A));
                    request(socket, 1, "engine.capabilities");
                    result(socket, 1, libraryCapabilities(A, true));
                    request(socket, 2, "library.providers");
                    result(socket, 2, "{\"providers\":[]}");
                    check(socket.getInputStream().read() == -1);
                }
                listener.setSoTimeout(250);
                try (var unexpected = listener.accept()) { check(!unexpected.isConnected()); }
                catch (SocketTimeoutException expected) { return null; }
                throw new AssertionError("Unexpected library retry");
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), loopback);
            try (var pairing = new PairingClient(binding);
                 var owner = DirectLocalSession.libraryOnly(() -> System.nanoTime() / 1_000_000, lane::add)) {
                var receipt = pairing.redeemTrustedEnvelope(envelope(origin));
                owner.attachLibrary(delivered::add);
                drain(lane);
                check(owner.acceptTrustedPairing(null, receipt.origin, pin, BEARER, A) == null);
                var authority = owner.acceptTrustedPairing(null, receipt);
                check(authority != null && owner.selectNetwork(authority, null,
                        new DirectLocalSession.Binding(binding.network(), binding.address())) == null);
                var selection = owner.selectNetwork(authority, null, binding);
                futureRejected(owner.connect(selection, null));
                var view = owner.connectLibrary(selection).get(3, TimeUnit.SECONDS);
                drain(lane);
                var live = delivered.get(delivered.size() - 1);
                check(live.stage() == DirectLocalSession.Stage.LIVE && live.view() == view && owner.view() == null);
                check(quiet.await(3, TimeUnit.SECONDS));
                firstAction.countDown();
                try {
                    owner.libraryProviders(view).get(3, TimeUnit.SECONDS);
                    throw new AssertionError("Forbidden library operation succeeded");
                } catch (ExecutionException expected) {
                    check(expected.getCause() instanceof SessionWatch.End denied && "forbidden".equals(denied.code));
                }
                var provider = owner.libraryProviders(view).get(3, TimeUnit.SECONDS).get(0);
                var pending = owner.libraryRoots(view, provider);
                check(holdingRoots.await(3, TimeUnit.SECONDS));
                var lostSelection = owner.networkLost(selection);
                check(lostSelection != null);
                drain(lane);
                var lost = delivered.get(delivered.size() - 1);
                check(lost.stage() == DirectLocalSession.Stage.UNAVAILABLE && lost.view() == null);
                futureRejected(pending);
                futureRejected(owner.libraryRoots(view, provider));
                futureRejected(owner.connectLibrary(selection));
                check(noReconnect.await(3, TimeUnit.SECONDS));
                // Same authenticated binding can be explicitly reselected; the old view cannot send on it.
                var replacement = owner.selectNetwork(authority, lostSelection, binding);
                var fresh = owner.connectLibrary(replacement).get(3, TimeUnit.SECONDS);
                check(fresh != view);
                futureRejected(owner.libraryProviders(view));
                check(owner.libraryProviders(fresh).get(3, TimeUnit.SECONDS).isEmpty());
            }
            peer.get(4, TimeUnit.SECONDS);
        }
    }

    private enum LibraryRejection {
        NO_LIBRARY, WRONG_HELLO, WRONG_CAPABILITIES, WATCH_ECHO, COMMAND_ECHO, UNSOLICITED_EVENT,
        LOCAL_REVOKE, OWNER_CLOSE
    }

    private static String libraryHello(String instance) { return HELLO.replace("\"engine\"", "\"" + instance + "\""); }

    private static String libraryCapabilities(String instance, boolean browse) {
        return CAP.replace("\"engine\"", "\"" + instance + "\"").replace("\"sessionWatch\":\"available\"",
                "\"sessionWatch\":\"unsupported\"" + (browse ? ",\"providerLibrary\":\"available\"" : ""));
    }

    private void libraryAdmission(LibraryRejection rejection) throws Exception {
        var lane = new LinkedBlockingQueue<Runnable>(1);
        var delivered = new ArrayList<DirectLocalSession.LibraryEvent>();
        var ready = new CountDownLatch(1);
        var held = new CountDownLatch(1);
        boolean pendingRead = rejection == LibraryRejection.LOCAL_REVOKE || rejection == LibraryRejection.OWNER_CLOSE;
        InetAddress loopback = InetAddress.getByName("127.0.0.1");
        try (var listener = (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 2, loopback)) {
            listener.setSoTimeout(4000);
            String origin = "https://localhost:" + listener.getLocalPort();
            var peer = new FutureTask<Void>(() -> {
                try (var socket = listener.accept()) {
                    pairingBody(socket);
                    pairingReceipt(socket, ",\"engineInstance\":\"" + A + "\"");
                }
                try (var socket = listener.accept()) {
                    socket.setSoTimeout(4000);
                    String echo = switch (rejection) {
                        case WATCH_ECHO -> "Cassist-Session-Watch: 1\r\n";
                        case COMMAND_ECHO -> "Cassist-Session-Commands: 1\r\n";
                        default -> "";
                    };
                    accept(socket, headers(socket, false), echo);
                    if (echo.isEmpty()) {
                        send(socket, libraryHello(rejection == LibraryRejection.WRONG_HELLO ? B : A));
                        if (rejection != LibraryRejection.WRONG_HELLO) {
                            request(socket, 1, "engine.capabilities");
                            result(socket, 1, libraryCapabilities(rejection == LibraryRejection.WRONG_CAPABILITIES ? B : A,
                                    rejection != LibraryRejection.NO_LIBRARY));
                            if (rejection == LibraryRejection.UNSOLICITED_EVENT) {
                                check(ready.await(3, TimeUnit.SECONDS));
                                send(socket, "{\"type\":\"watchEvent\"}");
                            }
                            if (pendingRead) {
                                request(socket, 2, "library.providers");
                                held.countDown();
                            }
                        }
                    }
                    check(socket.getInputStream().read() == -1);
                }
                return null;
            });
            var thread = new Thread(peer); thread.setDaemon(true); thread.start();
            var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), loopback);
            try (var pairing = new PairingClient(binding);
                 var owner = DirectLocalSession.libraryOnly(() -> System.nanoTime() / 1_000_000, lane::add)) {
                var receipt = pairing.redeemTrustedEnvelope(envelope(origin));
                owner.attachLibrary(delivered::add);
                drain(lane);
                var authority = owner.acceptTrustedPairing(null, receipt);
                var selection = owner.selectNetwork(authority, null, binding);
                var pending = owner.connectLibrary(selection);
                var terminal = switch (rejection) {
                    case NO_LIBRARY -> DirectLocalSession.Stage.UNSUPPORTED;
                    case WRONG_HELLO, WRONG_CAPABILITIES, LOCAL_REVOKE -> DirectLocalSession.Stage.DENIED;
                    default -> DirectLocalSession.Stage.UNAVAILABLE;
                };
                DirectLocalSession.LibraryView view = null;
                if (pendingRead) {
                    view = pending.get(3, TimeUnit.SECONDS);
                    drain(lane);
                    check(delivered.get(delivered.size() - 1).view() == view);
                    var read = owner.libraryProviders(view);
                    check(held.await(3, TimeUnit.SECONDS));
                    if (rejection == LibraryRejection.OWNER_CLOSE) closeOwner(owner);
                    else check(owner.revoke(authority) != null);
                    futureRejected(read);
                    futureRejected(owner.libraryProviders(view));
                    if (rejection == LibraryRejection.OWNER_CLOSE) {
                        check(lane.isEmpty());
                        peer.get(4, TimeUnit.SECONDS);
                        return;
                    }
                } else if (rejection == LibraryRejection.UNSOLICITED_EVENT) {
                    view = pending.get(3, TimeUnit.SECONDS);
                    ready.countDown();
                } else futureRejected(pending);
                // A delivery racing with teardown may sample RETIRING before the terminal stage.
                for (int i = 0; i < 3 && delivered.get(delivered.size() - 1).stage() != terminal; i++) drain(lane);
                var lost = delivered.get(delivered.size() - 1);
                check(lost.stage() == terminal && lost.view() == null);
                if (view != null) futureRejected(owner.libraryProviders(view));
            }
            peer.get(4, TimeUnit.SECONDS);
        }
    }

    private static void closeOwner(DirectLocalSession owner) { owner.close(); }

    private static void futureRejected(CompletableFuture<?> future) throws Exception {
        try { future.get(3, TimeUnit.SECONDS); throw new AssertionError("Unusable library operation succeeded"); }
        catch (ExecutionException expected) {
            check(expected.getCause() instanceof IOException || expected.getCause() instanceof CancellationException);
        } catch (CancellationException expected) { /* Retirement invalidated the pending view generation. */ }
    }

    private static void accept(Socket s, Map<String,String> headers, String extra) throws Exception {
        String key = headers.get("Sec-WebSocket-Key") + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
        String digest = Base64.getEncoder().encodeToString(MessageDigest.getInstance("SHA-1").digest(key.getBytes(StandardCharsets.US_ASCII)));
        s.getOutputStream().write(("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Protocol: cassist.app.v1\r\nSec-WebSocket-Accept: " + digest + "\r\n" + extra + "\r\n").getBytes(StandardCharsets.US_ASCII));
    }

    private static void send(Socket s, String text) throws IOException { frame(s, 129, text.getBytes(StandardCharsets.UTF_8)); }
    private static void frame(Socket s, int opcode, byte[] bytes) throws IOException {
        OutputStream out = s.getOutputStream(); out.write(opcode);
        if (bytes.length < 126) out.write(bytes.length);
        else { out.write(126); out.write(bytes.length >>> 8); out.write(bytes.length & 255); }
        out.write(bytes); out.flush();
    }
    private static String read(Socket s) throws IOException {
        var in = new DataInputStream(s.getInputStream()); in.readUnsignedByte(); int n = in.readUnsignedByte(); check((n & 128) != 0);
        n &= 127; if (n == 126) n = in.readUnsignedShort(); check(n <= 8192);
        byte[] mask = new byte[4], body = new byte[n]; in.readFully(mask); in.readFully(body);
        for (int i=0; i<n; i++) body[i] ^= mask[i & 3];
        return new String(body, StandardCharsets.UTF_8);
    }
    private static void request(Socket s, int id, String op) throws Exception {
        var m = WatchJson.parse(read(s)); check(m.get("op").equals(op) && WatchJson.number(m.get("id"), id, id) == id);
    }
    private static void ack(Socket s, String id, long seq) throws Exception {
        var m = WatchJson.parse(read(s)); check(m.get("type").equals("watchAck") && m.get("watchId").equals(id) && WatchJson.number(m.get("sequence"), seq, seq) == seq);
    }
    private static void result(Socket s, int id, String body) throws IOException { send(s, "{\"type\":\"result\",\"id\":" + id + ",\"body\":" + body + "}"); }
    private static String initial(String id, String snap) { return "{\"watchId\":\"" + id + "\",\"sequence\":0,\"snapshot\":" + snap + "}"; }
    private static String event(int seq) { return "{\"type\":\"watchEvent\",\"watchId\":\"" + B + "\",\"sequence\":" + seq + ",\"snapshot\":" + DETAIL + "}"; }
    private static void check(boolean pass) { if (!pass) throw new AssertionError("Fixture invariant failed"); }
}
