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
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Base64;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import javax.crypto.SecretKey;
import javax.crypto.spec.SecretKeySpec;
import javax.net.SocketFactory;
import org.junit.Before;
import org.junit.BeforeClass;
import org.junit.ClassRule;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

/**
 * The steps before, around and after the exchange, some with a scripted player. The real player is
 * in android/check-player. All values are made up.
 */
public final class PairingFlowTest {
    @ClassRule public static final TemporaryFolder TEMPORARY = new TemporaryFolder();
    private static PairingPlayer.Identity identity;

    @BeforeClass public static void certificate() throws Exception { identity = new PairingPlayer.Identity(TEMPORARY.getRoot()); }

    @Rule public final TemporaryFolder folder = new TemporaryFolder();
    private final List<Runnable> waiting = new ArrayList<>();
    private PairingFile file;
    private boolean stopped, keyStoreFails, networksFail;
    /** This step fails, after it has worked so many times, and then so many times. */
    private PairingFile.Step failing;
    private int good, failures = Integer.MAX_VALUE;
    /** Another cause damages the file just before this reading of it. */
    private int damagedReading;
    private Consumer<DirectLocalSession.Binding> network;
    private PairingFlow.Networks networks;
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
            @Override void before(Step step) throws IOException {
                if (step == Step.READ && --damagedReading == 0) Files.write(folder.getRoot().toPath().resolve("pairing"), new byte[]{1, 2, 3});
                if (step == failing && good-- <= 0 && failures-- > 0) throw new IOException("synthetic");
            }
            @Override void pause(long milliseconds) { /* No need to wait here. */ }
        };
        networks = new PairingFlow.Networks() {
            @Override public void start(LocalOrigin origin, Consumer<DirectLocalSession.Binding> listener) {
                if (networksFail) throw new SecurityException("synthetic");
                network = listener;
                stopped = false;
            }
            @Override public void stop() { stopped = true; }
        };
        flow = new PairingFlow(file, networks, Runnable::run, Runnable::run, waiting::add, () -> 1_800_000_000L);
    }

    private static DirectLocalSession.Binding loopback() {
        return DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), InetAddress.getLoopbackAddress());
    }

    private CompletableFuture<Outcome> pair(String code) {
        try { return flow.pair(PairingCode.code(code), "Synthetic phone"); } catch (PairingCode.Invalid invalid) { throw new AssertionError(invalid); }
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

    @Test public void endsWithoutANetworkAndCanBeRepeated() {
        var first = pair(code(8443, 'p', 'g'));
        network.accept(null);
        assertFalse(first.isDone());
        waiting.remove(0).run();
        assertEquals(Outcome.NO_LOCAL_NETWORK, now(first));
        assertTrue(stopped);
        pair(code(8443, 'p', 'g'));
        assertTrue(flow.running());
    }

    @Test public void aCodeThatWasNotSentCanBeUsedAgain() throws Exception {
        int port = closedPort();
        for (int i = 0; i < 2; i++) {
            var result = pair(code(port, 'p', 'g'));
            network.accept(loopback());
            assertEquals(Outcome.CANNOT_REACH, now(result));
            assertFalse(file.load().attemptOpen());
        }
    }

    @Test public void aLeftoverStaysKnownAfterAnAttemptThatSentNothing() throws Exception {
        file.beginAttempt("a".repeat(64));
        int port = closedPort();
        var result = pair(code(port, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.CANNOT_REACH, now(result));
        assertTrue(file.load().attemptOpen());
    }

    @Test public void aCodeThatMayHaveBeenSentIsNotSentAgain() throws Exception {
        file.beginAttempt(PairingFile.grantHash(secret('g')));
        var result = pair(code(8443, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.SENT_BEFORE, now(result));
        assertTrue(file.load().attemptOpen());
    }

    @Test public void anotherPlayerNeedsTheOldOneRemoved() throws Exception {
        file.save(new PairingFile.Pairing("https://127.0.0.1:8443", secret('q'), secret('b'), "control", 1_900_000_000L, 0, true), false);
        var result = pair(code(8443, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.OTHER_PLAYER, now(result));
        assertEquals(PairingFile.State.PAIRED, file.load().state());
    }

    /** It answers at the saved address with a key of its own, and has a good code for that key. Only removing the true one would help it. */
    @Test public void aFalseCassistAtTheSavedAddressGetsNothing() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            var mine = new PairingFile.Pairing("https://" + player.address(), secret('q'), secret('b'), "control", 1_900_000_000L, 0, true);
            file.save(mine, false);
            var played = player.play(PairingPlayer.receipt()); // It would gladly pair.
            var result = pair(player.code('g'));
            network.accept(loopback());
            assertEquals(Outcome.OTHER_PLAYER, now(result));
            assertEquals(List.of(), player.requests);
            assertFalse("nobody has connected", played.isDone());
            assertEquals(mine, file.load().pairing());
            assertFalse(file.load().attemptOpen());
        }
    }

    @Test public void sendsNothingIfTheMarkCannotBeSaved() throws Exception {
        try (var player = new ServerSocket(0, 1, InetAddress.getLoopbackAddress())) {
            failing = PairingFile.Step.WRITE;
            var result = pair(code(player.getLocalPort(), 'p', 'g'));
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
            var result = pair(code(player.getLocalPort(), 'p', 'g'));
            network.accept(loopback());
            assertEquals(Outcome.CANNOT_REACH, now(result));
            peer.get(5, TimeUnit.SECONDS);
        }
    }

    private Outcome pairWithNobody(int port) {
        var result = pair(code(port, 'p', 'g'));
        network.accept(loopback());
        return now(result);
    }

    @Test public void aMarkThatWasNotSavedForSureIsTakenBack() throws Exception {
        int port = closedPort();
        failing = PairingFile.Step.SYNC_FOLDER;
        assertEquals(Outcome.NOT_SAVED, pairWithNobody(port));
        assertFalse(file.load().attemptOpen());
        failing = null;
        assertEquals("the code still works", Outcome.CANNOT_REACH, pairWithNobody(port));
    }

    @Test public void keepsTheReasonIfTheMarkCannotBeTakenBack() throws Exception {
        failing = PairingFile.Step.WRITE;
        good = 1;
        assertEquals(Outcome.CANNOT_REACH, pairWithNobody(closedPort()));
        assertTrue(file.load().attemptOpen());
    }

    @Test public void saysWhyTheMarkCouldNotBeSaved() throws Exception {
        int port = closedPort();
        failing = PairingFile.Step.READ;
        good = 1;
        assertEquals(Outcome.STORE_UNAVAILABLE, pairWithNobody(port));
        failing = null;
        damagedReading = 2;
        assertEquals(Outcome.UNREADABLE, pairWithNobody(port));
    }

    @Test public void anUnexpectedFaultBeforeTheCodeWasSentEndsTheRun() throws Exception {
        var result = pair(code(8443, 'p', 'g'));
        network.accept(DirectLocalSession.Binding.revocable(new Sockets() {
            @Override public Socket createSocket() { throw new IllegalStateException("synthetic"); }
        }, InetAddress.getLoopbackAddress()));
        assertEquals(Outcome.CANNOT_REACH, now(result));
        assertFalse(flow.running());
        assertFalse(file.load().attemptOpen());
        assertEquals("the code still works", Outcome.CANNOT_REACH, pairWithNobody(closedPort()));
    }

    @Test public void anUnexpectedFaultAfterTheCodeWasSentIsUncertain() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            var played = player.play(PairingPlayer.REFUSED);
            var result = pair(player.code('g'));
            network.accept(DirectLocalSession.Binding.revocable(new Sockets() {
                @Override public Socket createSocket() {
                    return new Socket() {
                        @Override public synchronized void close() throws IOException {
                            super.close();
                            throw new IllegalStateException("synthetic");
                        }
                    };
                }
            }, InetAddress.getLoopbackAddress()));
            assertEquals(Outcome.UNCERTAIN, now(result));
            PairingPlayer.finished(played);
            assertEquals(1, player.requests.size());
            assertFalse(flow.running());
            assertTrue(file.load().attemptOpen());
        }
    }

    /** The app only ever asks for a socket that is not connected. */
    private abstract static class Sockets extends SocketFactory {
        @Override public Socket createSocket(String host, int port) { throw new UnsupportedOperationException(); }
        @Override public Socket createSocket(String host, int port, InetAddress local, int from) { throw new UnsupportedOperationException(); }
        @Override public Socket createSocket(InetAddress host, int port) { throw new UnsupportedOperationException(); }
        @Override public Socket createSocket(InetAddress host, int port, InetAddress local, int from) { throw new UnsupportedOperationException(); }
    }

    @Test public void aSearchThatCannotStartEndsTheRun() throws Exception {
        networksFail = true;
        assertEquals(Outcome.NO_LOCAL_NETWORK, now(pair(code(8443, 'p', 'g'))));
        assertFalse(flow.running());
        networksFail = false;
        assertEquals(Outcome.CANNOT_REACH, pairWithNobody(closedPort()));
    }

    private static PairingFile.Pairing received(PairingPlayer player) {
        return new PairingFile.Pairing("https://" + player.address(), identity.pin, PairingPlayer.BEARER, "control",
                PairingPlayer.EXPIRES, 1_800_000_000L, false);
    }

    private Outcome pair(PairingPlayer player, String... answers) throws Exception {
        var played = player.play(answers);
        var result = pair(player.code('g'));
        network.accept(loopback());
        var outcome = now(result);
        PairingPlayer.finished(played);
        return outcome;
    }

    @Test public void pairs() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            assertEquals(Outcome.PAIRED, pair(player, PairingPlayer.receipt()));
            assertEquals(received(player), file.load().pairing());
            assertFalse(file.load().attemptOpen());
            assertTrue(stopped);
            assertEquals("the code works once", Outcome.SENT_BEFORE, now(again(player)));
            assertEquals(received(player), file.load().pairing());
        }
    }

    private CompletableFuture<Outcome> again(PairingPlayer player) throws IOException {
        var result = pair(player.code('g'));
        network.accept(loopback());
        return result;
    }

    @Test public void aLeftoverStaysKnownAfterASuccess() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            file.beginAttempt("a".repeat(64));
            assertEquals(Outcome.PAIRED, pair(player, PairingPlayer.receipt()));
            assertTrue(file.load().attemptOpen());
        }
    }

    @Test public void aRefusedCodeLeavesNothingOpen() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            assertEquals(Outcome.CODE_REFUSED, pair(player, PairingPlayer.REFUSED));
            assertEquals(PairingFile.State.EMPTY, file.load().state());
            assertFalse(file.load().attemptOpen());
        }
    }

    @Test public void aRefusalAfterASaveIsUncertain() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            assertEquals(Outcome.UNCERTAIN, pair(player, PairingPlayer.SAVING, PairingPlayer.REFUSED));
            assertTrue(file.load().attemptOpen());
            assertEquals(Outcome.SENT_BEFORE, now(again(player)));
        }
    }

    @Test public void sendsNothingToAnotherPlayer() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            var played = player.play(PairingPlayer.receipt());
            var result = pair(player.codeWithAnotherPin('g'));
            network.accept(loopback());
            assertEquals(Outcome.NOT_CONFIRMED, now(result));
            PairingPlayer.finished(played);
            assertEquals(List.of(), player.requests);
            assertFalse(file.load().attemptOpen());
            assertEquals("the grant was not sent", Outcome.PAIRED, pair(player, PairingPlayer.receipt()));
        }
    }

    @Test public void cancelAfterTheCodeWasSentIsUncertain() throws Exception {
        var lane = new LinkedBlockingQueue<Runnable>(); // The test thread is the lane.
        flow = new PairingFlow(file, networks, task -> {
            var worker = new Thread(task, "Test worker");
            worker.setDaemon(true);
            worker.start();
        }, lane::add, waiting::add, () -> 1_800_000_000L);
        try (var player = new PairingPlayer(identity)) {
            var played = player.play(PairingPlayer.SILENT);
            var result = again(player);
            assertTrue(player.asked.await(PairingPlayer.PATIENCE_MS, TimeUnit.MILLISECONDS));
            assertFalse(result.isDone());
            flow.cancel();
            var end = lane.poll(PairingPlayer.PATIENCE_MS, TimeUnit.MILLISECONDS);
            assertNotNull(end);
            end.run();
            assertEquals(Outcome.UNCERTAIN, now(result));
            PairingPlayer.finished(played);
            assertFalse(flow.running());
            assertTrue(stopped);
            assertTrue(file.load().attemptOpen());
        }
    }

    @Test public void saysThatTheOldPairingIsStillOnThePlayer() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            file.save(new PairingFile.Pairing("https://" + player.address(), identity.pin, secret('o'), "read", 1_900_000_000L, 0, true), false);
            assertEquals(Outcome.PAIRED_AGAIN, pair(player, PairingPlayer.receipt()));
            assertEquals(received(player), file.load().pairing());
        }
    }

    @Test public void savesAgainAfterAFailure() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            failing = PairingFile.Step.WRITE;
            good = 1; // The mark.
            failures = 3;
            assertEquals(Outcome.PAIRED, pair(player, PairingPlayer.receipt()));
            assertEquals(received(player), file.load().pairing());
            assertFalse(file.load().attemptOpen());
        }
    }

    @Test public void isPairedIfOnlyTheLastSyncFails() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            failing = PairingFile.Step.SYNC_FOLDER;
            good = 1;
            assertEquals(Outcome.PAIRED, pair(player, PairingPlayer.receipt()));
            assertEquals(received(player), file.load().pairing());
        }
    }

    @Test public void aPairingThatCannotBeSavedIsUncertain() throws Exception {
        try (var player = new PairingPlayer(identity)) {
            failing = PairingFile.Step.WRITE;
            good = 1;
            assertEquals(Outcome.UNCERTAIN, pair(player, PairingPlayer.receipt()));
            assertEquals(PairingFile.State.EMPTY, file.load().state());
            assertTrue(file.load().attemptOpen());
        }
    }

    @Test public void cancelBeforeANetworkEndsAtOnce() {
        var result = pair(code(8443, 'p', 'g'));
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
        var result = pair(code(8443, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.STORE_UNAVAILABLE, now(result));
    }

    @Test public void saysWhenTheStoreCannotBeRead() throws Exception {
        Files.write(folder.getRoot().toPath().resolve("pairing"), new byte[]{1, 2, 3});
        var result = pair(code(8443, 'p', 'g'));
        network.accept(loopback());
        assertEquals(Outcome.UNREADABLE, now(result));
    }
}
