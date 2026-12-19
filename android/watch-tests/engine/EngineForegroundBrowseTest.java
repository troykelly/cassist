package app.cassist.android;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.List;
import java.util.Set;
import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;
import java.util.function.Predicate;
import javax.net.SocketFactory;

/** Pinned, receipt-anchored JVM library owner against the real Linux v2 foreground child. */
public final class EngineForegroundBrowseTest {
    private static final int SECONDS = 8;
    private static final String ENVELOPE = "FOREGROUND_BROWSE_ENVELOPE ";
    private static final String OK = "FOREGROUND_BROWSE_OK";

    private static void check(boolean valid, String message) { if (!valid) throw new AssertionError(message); }

    private static final class Fixture implements AutoCloseable {
        private final Process child;
        private final Reader replies;

        Fixture(String[] command) throws IOException {
            var builder = new ProcessBuilder(command);
            builder.environment().put("CASSIST_SYNTHETIC_FOREGROUND_BROWSE_TEST", "1");
            child = builder.redirectError(ProcessBuilder.Redirect.DISCARD).start();
            replies = child.inputReader(StandardCharsets.US_ASCII);
        }

        private String reply() throws IOException {
            var line = new StringBuilder();
            for (int i = 0; i < 1024; i++) {
                int ch = replies.read();
                if (ch == '\n') return line.toString();
                if (ch < 0) break;
                line.append((char) ch);
            }
            throw new IOException("Invalid foreground browse fixture reply");
        }

        private <T> T bounded(Callable<T> action) throws Exception {
            var task = new FutureTask<>(action);
            var reader = new Thread(task, "Synthetic foreground browse fixture reader");
            reader.setDaemon(true);
            reader.start();
            return task.get(SECONDS, TimeUnit.SECONDS);
        }

        byte[] envelope() throws Exception {
            return bounded(() -> {
                for (int i = 0; i < 8; i++) {
                    var line = reply();
                    int start = line.indexOf(ENVELOPE); // libtest may prefix the test name.
                    if (start < 0) continue;
                    var payload = line.substring(start + ENVELOPE.length());
                    var fields = WatchJson.parse(payload);
                    check(fields.keySet().equals(Set.of("version", "origin", "spkiSha256", "grant")), "Unexpected fixture envelope");
                    var origin = URI.create((String)fields.get("origin"));
                    check("127.0.0.1".equals(origin.getHost()), "Expected synthetic loopback");
                    return payload.getBytes(StandardCharsets.US_ASCII);
                }
                throw new IOException("Missing foreground browse fixture envelope");
            });
        }

        void phase(int opcode) throws Exception {
            child.getOutputStream().write(opcode);
            child.getOutputStream().flush();
            check(OK.equals(bounded(this::reply)), "Foreground browse checkpoint failed");
        }

        @Override public void close() {
            try {
                child.getOutputStream().close();
                check(child.waitFor(SECONDS, TimeUnit.SECONDS) && child.exitValue() == 0, "Foreground browse fixture did not stop cleanly");
            } catch (IOException failure) {
                throw new AssertionError("Could not close foreground browse fixture pipe");
            } catch (InterruptedException failure) {
                Thread.currentThread().interrupt();
                throw new AssertionError("Interrupted closing foreground browse fixture");
            } finally {
                if (child.isAlive()) {
                    child.descendants().forEach(ProcessHandle::destroyForcibly);
                    child.destroyForcibly();
                    try { check(child.waitFor(2, TimeUnit.SECONDS), "Foreground browse fixture was not reaped"); }
                    catch (InterruptedException failure) { Thread.currentThread().interrupt(); }
                }
            }
        }
    }

    private static final class Network extends SocketFactory {
        final AtomicInteger sockets = new AtomicInteger();
        @Override public Socket createSocket() { sockets.incrementAndGet(); return new Socket(); }
        @Override public Socket createSocket(String h, int p) { throw new AssertionError(); }
        @Override public Socket createSocket(String h, int p, InetAddress a, int q) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress a, int p) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress a, int p, InetAddress b, int q) { throw new AssertionError(); }
    }

    private static void drain(BlockingQueue<Runnable> lane, BooleanSupplier ready) throws Exception {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(SECONDS);
        while (!ready.getAsBoolean()) {
            long remaining = deadline - System.nanoTime();
            var next = remaining > 0 ? lane.poll(remaining, TimeUnit.NANOSECONDS) : null;
            check(next != null, "Missing foreground delivery");
            next.run();
        }
    }

    private static <T> ForegroundLibrary.Result<T> read(BlockingQueue<Runnable> lane,
            Predicate<Consumer<ForegroundLibrary.Result<T>>> intent) throws Exception {
        var received = new java.util.concurrent.atomic.AtomicReference<ForegroundLibrary.Result<T>>();
        check(intent.test(received::set), "Explicit read was refused");
        drain(lane, () -> received.get() != null);
        return received.get();
    }

    public static void main(String[] args) throws Exception {
        var network = new Network();
        var binding = DirectLocalSession.Binding.revocable(network, InetAddress.getByAddress(new byte[]{127, 0, 0, 1}));
        var lane = new ArrayBlockingQueue<Runnable>(1);
        var event = new ForegroundLibrary.State[1];
        try (var fixture = new Fixture(args);
             var owner = new ForegroundLibrary(() -> System.nanoTime() / 1_000_000, lane::add, value -> event[0] = value)) {
            var selection = owner.choose(binding);
            check(selection != null && network.sockets.get() == 0 && !owner.connect(selection), "Selection was not inert");
            byte[] envelope = fixture.envelope();
            try { check(owner.pair(selection, envelope), "Explicit pairing refused"); }
            finally { Arrays.fill(envelope, (byte) 0); }
            drain(lane, () -> event[0].stage() == ForegroundLibrary.Stage.PAIRED);
            check(event[0].view() == null && network.sockets.get() == 1, "Pairing implicitly connected");
            check(owner.connect(selection), "Explicit connection refused");
            drain(lane, () -> event[0].stage() == ForegroundLibrary.Stage.LIVE);
            var view = event[0].view();
            check(view != null, "Browse readiness did not expose a lease");
            check(network.sockets.get() == 2, "Unsolicited socket during admission");
            fixture.phase('S');

            var providers = EngineForegroundBrowseTest.<List<LibraryBrowse.Provider>>read(lane, cb -> owner.providers(view, cb)).value();
            check(providers != null, "Provider read failed");
            check(providers.size() == 1 && "audiobookshelf".equals(providers.get(0).kind()), "Unexpected scoped providers");
            fixture.phase('P');
            var roots = EngineForegroundBrowseTest.<LibraryBrowse.Page>read(lane, cb -> owner.roots(view, providers.get(0), cb)).value();
            check(roots != null, "Root read failed");
            check(roots.items().size() == 1 && !roots.more(), "Sibling root escaped the grant scope");
            var root = roots.items().get(0);
            check("Fiction".equals(root.title()) && root.children(), "Expected permitted root");
            fixture.phase('R');
            var forged = new LibraryBrowse.Item("abs-hidden", root.provider(), root.kind(), root.title(), null, null, true);
            check(!EngineForegroundBrowseTest.<LibraryBrowse.Page>read(lane, cb -> owner.children(view, forged, cb)).succeeded(), "Forged row accepted");
            fixture.phase('F');
            var children = EngineForegroundBrowseTest.<LibraryBrowse.Page>read(lane, cb -> owner.children(view, root, cb)).value();
            check(children != null, "Child read failed");
            check(children.more() && children.items().size() == 32 && children.items().stream().allMatch(row -> "Story".equals(row.title())),
                    "Expected one bounded page and no auto-pagination");
            fixture.phase('C');
            check(lane.poll(200, TimeUnit.MILLISECONDS) == null, "Idle connection published unsolicited work");
            fixture.phase('A');

            var held = new AtomicInteger();
            check(owner.refresh(view, result -> held.incrementAndGet()), "Held refresh was refused");
            fixture.phase('V'); // Wait for the actual upstream request, revoke, and witness abandonment.
            drain(lane, () -> event[0].stage() == ForegroundLibrary.Stage.UNAVAILABLE);
            check(event[0].view() == null && held.get() == 0, "Revocation retained a browse view or delivered a retired result");
            check(!owner.children(view, root, result -> { throw new AssertionError("Stale read callback"); }), "Stale view accepted");
            check(!owner.connect(selection), "Revocation reused old selection");
            binding.invalidate();
            check(owner.choose(binding) == null, "Locally invalidated network generation was reselected");
            // Consume a coalesced final terminal signal without allowing stale data.
            while (!lane.isEmpty()) lane.remove().run();
            check(lane.poll(200, TimeUnit.MILLISECONDS) == null && network.sockets.get() == 2,
                    "Revocation caused automatic retry");
            fixture.phase('D');
        }
        System.out.println("Linux foreground JVM scoped browse proof passed");
    }
}
