package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import app.cassist.android.PairingFlow.Outcome;
import java.io.IOException;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Base64;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import javax.crypto.SecretKey;
import javax.crypto.spec.SecretKeySpec;
import javax.net.SocketFactory;
import org.junit.Before;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

/**
 * What the flow does before and around the exchange. The exchange itself needs a player:
 * android/check-watch and android/check-player test it. All values are made up.
 */
public final class PairingFlowTest {
    @Rule public final TemporaryFolder folder = new TemporaryFolder();
    private final List<Runnable> waiting = new ArrayList<>();
    private PairingFile file;
    private boolean full, stopped, keyStoreFails;
    private Consumer<DirectLocalSession.Binding> network;
    private PairingFlow flow;

    private static String secret(char value) {
        byte[] bytes = new byte[32];
        Arrays.fill(bytes, (byte) value);
        return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    private static String code(int port, char pin, char grant) {
        return Base64.getUrlEncoder().withoutPadding().encodeToString(("{\"version\":1,\"origin\":\"https://127.0.0.1:" + port
                + "\",\"spkiSha256\":\"" + secret(pin) + "\",\"grant\":\"" + secret(grant) + "\"}").getBytes(StandardCharsets.UTF_8));
    }

    @Before public void prepare() {
        file = new PairingFile(folder.getRoot(), new PairingFile.Key() {
            private SecretKey key;
            @Override public SecretKey get(boolean create) {
                if (keyStoreFails) throw new java.security.ProviderException("synthetic");
                if (key == null && create) key = new SecretKeySpec(new byte[32], "AES");
                return key;
            }
            @Override public void delete() { key = null; }
        }) {
            @Override void before(Step step) throws IOException { if (full && step == Step.WRITE) throw new IOException("full"); }
            @Override void pause(long milliseconds) { /* No need to wait here. */ }
        };
        flow = new PairingFlow(file, new PairingFlow.Networks() {
            @Override public void start(LocalOrigin origin, Consumer<DirectLocalSession.Binding> listener) { network = listener; stopped = false; }
            @Override public void stop() { stopped = true; }
        }, Runnable::run, Runnable::run, waiting::add, () -> 1_800_000_000L);
    }

    private static DirectLocalSession.Binding loopback() {
        return DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), InetAddress.getLoopbackAddress());
    }

    private static Outcome now(CompletableFuture<Outcome> result) {
        var outcome = result.getNow(null);
        assertNotNull("it has ended", outcome);
        return outcome;
    }

    /** A port where nobody listens. */
    private static int closedPort() throws IOException {
        try (var probe = new ServerSocket(0)) { return probe.getLocalPort(); }
    }

    @Test public void refusesBadInputWithoutANetwork() {
        assertEquals(Outcome.INVALID_ADDRESS, now(flow.pair("http://127.0.0.1:8443", code(8443, 'p', 'g'))));
        assertEquals(Outcome.INVALID_CODE, now(flow.pair("127.0.0.1:8443", "short")));
        assertEquals(Outcome.ADDRESS_MISMATCH, now(flow.pair("127.0.0.1:8444", code(8443, 'p', 'g'))));
        assertEquals(null, network);
        assertFalse(flow.running());
    }

    @Test public void endsWithoutANetworkAndCanBeRepeated() {
        var first = flow.pair("127.0.0.1:8443", code(8443, 'p', 'g'));
        network.accept(null);
        assertFalse(first.isDone());
        waiting.remove(0).run();
        assertEquals(Outcome.NO_LOCAL_NETWORK, now(first));
        assertTrue(stopped);
        flow.pair("127.0.0.1:8443", code(8443, 'p', 'g'));
        assertTrue(flow.running());
    }

    @Test public void aCodeThatWasNotSentCanBeUsedAgain() throws Exception {
        int port = closedPort();
        for (int i = 0; i < 2; i++) {
            var result = flow.pair("127.0.0.1:" + port, code(port, 'p', 'g'));
            network.accept(loopback());
            assertEquals(Outcome.CANNOT_REACH, now(result));
            assertFalse(file.load().attemptOpen());
        }
    }

    @Test public void aLeftoverStaysKnownAfterAnAttemptThatSentNothing() throws Exception {
        file.beginAttempt("a".repeat(64));
        int port = closedPort();
        var result = flow.pair("127.0.0.1:" + port, code(port, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.CANNOT_REACH, now(result));
        assertTrue(file.load().attemptOpen());
    }

    @Test public void aCodeThatMayHaveBeenSentIsNotSentAgain() throws Exception {
        file.beginAttempt(PairingFile.grantHash(secret('g')));
        var result = flow.pair("127.0.0.1:8443", code(8443, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.CODE_REFUSED, now(result));
        assertTrue(file.load().attemptOpen());
    }

    @Test public void anotherPlayerNeedsTheOldOneRemoved() throws Exception {
        file.save(new PairingFile.Pairing("https://127.0.0.1:8443", secret('q'), secret('b'), "control", 1_900_000_000L, 0, true), false);
        var result = flow.pair("127.0.0.1:8443", code(8443, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.OTHER_PLAYER, now(result));
        assertEquals(PairingFile.State.PAIRED, file.load().state());
    }

    @Test public void sendsNothingIfTheMarkCannotBeSaved() throws Exception {
        try (var player = new ServerSocket(0, 1, InetAddress.getLoopbackAddress())) {
            full = true;
            var result = flow.pair("127.0.0.1:" + player.getLocalPort(), code(player.getLocalPort(), 'p', 'g'));
            network.accept(loopback());
            assertEquals(Outcome.NOT_SAVED, now(result));
            player.setSoTimeout(100);
            boolean contacted = true;
            try (Socket ignored = player.accept()) { assertNotNull(ignored); } catch (java.net.SocketTimeoutException none) { contacted = false; }
            assertFalse(contacted);
        }
    }

    @Test public void aPeerThatHangsUpIsNotAWrongPlayer() throws Exception {
        try (var player = new ServerSocket(0, 1, InetAddress.getLoopbackAddress())) {
            var peer = CompletableFuture.runAsync(() -> {
                try (Socket one = player.accept()) { assertTrue(one.getInputStream().read() >= 0); }
                catch (IOException failed) { throw new java.io.UncheckedIOException(failed); }
            });
            var result = flow.pair("127.0.0.1:" + player.getLocalPort(), code(player.getLocalPort(), 'p', 'g'));
            network.accept(loopback());
            assertEquals(Outcome.CANNOT_REACH, now(result));
            peer.get(5, TimeUnit.SECONDS);
        }
    }

    @Test public void cancelBeforeANetworkEndsAtOnce() {
        var result = flow.pair("127.0.0.1:8443", code(8443, 'p', 'g'));
        flow.cancel();
        assertEquals(Outcome.CANCELLED, now(result));
        assertTrue(stopped);
        network.accept(loopback()); // Too late: nothing happens.
        assertFalse(file.load().attemptOpen());
    }

    @Test public void saysWhenTheStoreFailsForNow() throws Exception {
        file.beginAttempt("a".repeat(64));
        file.endAttempt();
        keyStoreFails = true;
        var result = flow.pair("127.0.0.1:8443", code(8443, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.STORE_UNAVAILABLE, now(result));
    }

    @Test public void saysWhenTheStoreCannotBeRead() throws Exception {
        java.nio.file.Files.write(folder.getRoot().toPath().resolve("pairing"), new byte[]{1, 2, 3});
        var result = flow.pair("127.0.0.1:8443", code(8443, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.UNREADABLE, now(result));
    }
}
