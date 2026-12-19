package app.cassist.android;

import java.io.*;
import java.net.InetAddress;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.*;
import javax.net.SocketFactory;
import static app.cassist.android.EngineLibraryTest.*;

/** Real pinned TLS to Rust; deliberately withhold the next read to simulate losing a receipt. */
public final class EngineCommandsTest {
    private static final class Fixture implements AutoCloseable {
        final Process child;
        final BufferedReader output;
        final String pin, token, instance, selected;
        final URI origin;
        Fixture(String[] command) throws Exception {
            var builder = new ProcessBuilder(command).redirectError(ProcessBuilder.Redirect.DISCARD);
            builder.environment().put("CASSIST_SYNTHETIC_COMMAND_TEST", "1");
            child = builder.start(); output = child.inputReader(StandardCharsets.UTF_8);
            try {
                var fields = WatchJson.parse(marker("COMMAND_FIXTURE "));
                origin = URI.create((String)fields.get("origin"));
                check("https".equals(origin.getScheme()) && "127.0.0.1".equals(origin.getHost()), "Not a synthetic loopback");
                pin = (String)fields.get("pin"); token = (String)fields.get("token"); instance = (String)fields.get("instance");
                selected = (String)fields.get("session");
            } catch (Exception | AssertionError error) { child.destroyForcibly(); throw error; }
        }
        private String marker(String prefix) throws IOException {
            for (String line; (line = output.readLine()) != null;) {
                int n = line.indexOf(prefix); if (n >= 0) return line.substring(n + prefix.length());
            }
            throw new IOException("Synthetic fixture response missing");
        }
        @Override public void close() {
            try {
                var input = child.outputWriter(StandardCharsets.UTF_8); input.write("stop\n"); input.flush();
                marker("COMMAND_OK");
                check(child.waitFor(5, TimeUnit.SECONDS) && child.exitValue() == 0, "Fixture failed");
            } catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new AssertionError(e); }
            catch (IOException e) { throw new AssertionError(e); }
            finally { if (child.isAlive()) child.destroyForcibly(); }
        }
    }

    private static final class Channel implements AutoCloseable {
        final WatchSocket socket = new WatchSocket();
        final SessionWatch session;
        final Thread thread;
        final BlockingQueue<SessionWatch.Detail> details = new ArrayBlockingQueue<>(8);
        final CountDownLatch blocked = new CountDownLatch(1), release = new CountDownLatch(1);
        volatile boolean hold;
        Channel(Fixture fixture, QueueCommand.Guard guard) throws Exception {
            boolean echo = socket.open(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"),
                    "127.0.0.1", fixture.origin.getRawAuthority(), fixture.origin.getPort(), fixture.pin, fixture.token);
            check(echo && socket.commandsEcho(), "Missing negotiated bindings");
            var field = WatchSocket.class.getDeclaredField("input"); field.setAccessible(true);
            var old = (BufferedInputStream)field.get(socket);
            field.set(socket, new BufferedInputStream(old) {
                private void waitAfterRead() throws IOException {
                    if (!hold) return;
                    blocked.countDown();
                    try { if (!release.await(6, TimeUnit.SECONDS)) throw new IOException("Test gate timeout"); }
                    catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new IOException(e); }
                }
                @Override public synchronized int read() throws IOException {
                    int n = old.read(); waitAfterRead(); return n;
                }
                @Override public synchronized int read(byte[] b, int offset, int len) throws IOException {
                    int n = old.read(b, offset, len); waitAfterRead(); return n;
                }
            });
            session = new SessionWatch(socket, () -> System.nanoTime()/1_000_000, new SessionWatch.Consumer() {
                public String sessions(List<String> ids) { check(ids.size() == 1,"Expected one owned session"); return ids.get(0); }
                public void detail(SessionWatch.Detail detail) { check(details.offer(detail),"Unexpected detail burst"); }
            }, guard, () -> true);
            thread = new Thread(() -> {
                try { session.run(echo, fixture.instance, id -> {}); }
                catch (IOException closed) { /* fixture explicitly retires the socket */ }
            });
            thread.setDaemon(true); thread.start();
        }
        SessionWatch.Detail detail() throws InterruptedException {
            var detail = details.poll(5, TimeUnit.SECONDS);
            check(detail != null && detail.controlAllowed(), "Expected editable detail"); return detail;
        }
        @Override public void close() {
            session.shutdown(); release.countDown();
            try { thread.join(6000); check(!thread.isAlive(), "Reader leaked"); }
            catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new AssertionError(e); }
        }
    }

    public static void main(String[] command) throws Exception {
        composed(command);
        try (Fixture fixture = new Fixture(command)) {
            var guard = new QueueCommand.Guard();
            try (var channel = new Channel(fixture, guard)) {
                var initial = channel.detail();
                check(get(channel.session.libraryAvailability()), "Missing library capability");
                check(get(channel.session.library().providers()).size() == 2, "Library read on same connection failed");
                var first = initial.queue().get(0).id();
                var second = initial.queue().get(1).id();
                check(get(channel.session.edit(initial, second, first, false)).state().equals("accepted"), "Move not accepted");
                var moved = channel.detail();
                check(moved.queue().get(0).id().equals(second) && !moved.revision().equals(initial.revision()), "Move not observed");
                check(get(channel.session.edit(initial, first, null, true)).equals(QueueCommand.UNSENT), "Obsolete projection was writable");
                // Wait for the owner to finish publishing the watch update before starting another explicit action.
                check(get(channel.session.library().providers()).size() == 2, "Read after accepted move failed");
                channel.hold = true;
                var lost = channel.session.edit(moved, second, null, true);
                check(channel.blocked.await(5, TimeUnit.SECONDS), "No engine response to ambiguous remove");
                check(get(channel.session.edit(moved, first, null, true)).equals(QueueCommand.UNSENT), "Second pending write was not refused");
                channel.session.library().reset();
                check(!lost.isDone(), "Library cancellation settled a mutation");
                channel.session.shutdown();
                check(get(lost).equals(QueueCommand.UNKNOWN) && guard.uncertain(), "Missing ambiguous outcome");
            }
            try (var channel = new Channel(fixture, guard)) {
                var reconciled = channel.detail();
                check(get(channel.session.libraryAvailability()), "Missing availability after explicit reconnect");
                check(reconciled.queue().size() == 1, "Lost result did not preserve authoritative remove");
                String entry = reconciled.queue().get(0).id();
                check(get(channel.session.edit(reconciled, entry, null, true)).equals(QueueCommand.UNSENT), "Write before acknowledgment");
                check(channel.session.acknowledgeUncertainty(), "Fresh authorized detail did not allow explicit acknowledgment");
                check(get(channel.session.edit(reconciled, entry, null, true)).state().equals("accepted"), "New affirmative edit failed");
                check(channel.detail().queue().isEmpty(), "Unexpected replay or duplicate effect");
            }
        }
        System.out.println("Real Rust/JVM stopped queue commands: shared watch/read socket, one slot, lost receipt, fresh authorized watch, no replay.");
    }

    private static void composed(String[] command) throws Exception {
        try (var fixture = new Fixture(command);
             var app = new DirectLocalSession(() -> System.nanoTime()/1_000_000)) {
            var address = InetAddress.getByAddress(new byte[]{127, 0, 0, 1});
            var network = SocketFactory.getDefault();
            var binding = new DirectLocalSession.Binding(network, address);
            var wrong = app.acceptTrustedPairing(null, fixture.origin, "A".repeat(43), fixture.token, fixture.instance);
            var wrongNetwork = app.selectNetwork(wrong, null, binding);
            reject(app.connect(wrongNetwork, fixture.selected), null);
            reject(app.connect(wrongNetwork, fixture.selected), null);
            check(app.view() == null, "Bad pin retained protected state");
            var denied = app.acceptTrustedPairing(wrong, fixture.origin, fixture.pin, "A".repeat(43), fixture.instance);
            var deniedNetwork = app.selectNetwork(denied, null, binding);
            reject(app.connect(deniedNetwork, fixture.selected), null);
            reject(app.connect(deniedNetwork, fixture.selected), null);
            check(app.view() == null, "Rejected bearer retained protected state");
            var authority = app.acceptTrustedPairing(denied, fixture.origin, fixture.pin, fixture.token, fixture.instance);
            var a = app.selectNetwork(authority, null, binding);
            var b = app.selectNetwork(authority, a, binding);
            check(a != null && b != null && app.view() == null, "Selection implicitly opened a connection");
            reject(app.connect(a, fixture.selected), null);
            var initial = get(app.connect(b, fixture.selected));
            check(app.networkLost(a) == null && app.revoke(denied) == null &&
                    app.acceptTrustedPairing(denied, fixture.origin, fixture.pin, fixture.token, fixture.instance) == null &&
                    app.view() == initial, "Stale network or authority disturbed current view");
            check(initial.browse() && initial.detail().controlAllowed() && initial.detail().queue().size() == 2,
                    "Fresh joint projection missing");
            var emby = get(app.providers(initial)).stream().filter(p -> p.kind().equals("emby")).findFirst().orElseThrow();
            var root = get(app.roots(initial, emby)).items().get(0);
            var song = get(app.children(initial, root)).items().stream().filter(i -> i.kind().equals("song")).findFirst().orElseThrow();
            check("Synthetic song detail".equals(get(app.detail(initial, song)).description()), "Composed Audio detail missing");
            var refreshed = get(app.refresh(initial));
            reject(app.detail(initial, song), null);
            var currentSong = refreshed.items().stream().filter(i -> i.kind().equals("song")).findFirst().orElseThrow();
            check("Synthetic song detail".equals(get(app.detail(initial, currentSong)).description()), "Refresh did not renew detail proof");
            check(get(app.edit(initial, song.id(), null, true)).equals(QueueCommand.UNSENT), "Library locator became a queue entry");
            var first = initial.detail().queue().get(0).id();
            var second = initial.detail().queue().get(1).id();
            check(get(app.edit(initial, second, first, false)).state().equals("accepted"), "Move not accepted");
            var absent = app.networkLost(b);
            check(app.view() == null && get(app.edit(initial, second, null, true)).equals(QueueCommand.UNSENT),
                    "Retired projection retained control");
            reject(app.providers(initial), null);
            check(app.selectNetwork(authority, null, binding) == null, "Unfenced selection after loss");
            var c = app.selectNetwork(authority, absent, binding);
            var fresh = get(app.connect(c, fixture.selected));
            check(fresh.detail().queue().get(0).id().equals(second), "Fresh snapshot did not confirm move");
            reject(app.detail(fresh, song), null);
            check(get(app.edit(fresh, first, null, true)).state().equals("accepted"), "Remove was not accepted");
            var revoked = app.revoke(authority);
            check(app.view() == null, "Revocation retained a projection");
            reject(app.connect(c, fixture.selected), null);
            check(app.acceptTrustedPairing(authority, fixture.origin, fixture.pin, fixture.token, fixture.instance) == null,
                    "Retired authority renewed the connection");
            var renewed = app.acceptTrustedPairing(revoked, fixture.origin, fixture.pin, fixture.token, fixture.instance);
            var d = app.selectNetwork(renewed, null, binding);
            var repaired = get(app.connect(d, fixture.selected));
            check(repaired.detail().queue().stream().map(SessionWatch.Entry::id).toList().equals(List.of(second)),
                    "Reauthentication replayed or lost an acknowledged mutation");
        }
    }
}
