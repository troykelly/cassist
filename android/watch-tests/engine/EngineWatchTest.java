package app.cassist.android;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import java.util.concurrent.*;
import javax.net.SocketFactory;

/** Exercises actual WatchSocket and SessionWatch on the real engine, never an HTTP app fallback. */
public final class EngineWatchTest {
    private static final long QUIET_MS = 65_000;
    private static long now() { return System.nanoTime() / 1_000_000; }
    private static void check(boolean ok, String message) { if (!ok) throw new AssertionError(message); }

    /** Test-only wire counters. Observe frames after TLS authentication and upgrade; retain no bodies. */
    private static final class Counts extends OutputStream {
        final OutputStream target;
        int capabilities, watches, acks, closes, unexpected, control;
        Counts(OutputStream target) { this.target = target; }
        synchronized List<Integer> snapshot() { return List.of(capabilities, watches, acks, closes, unexpected, control); }
        @Override public void write(int b) { throw new AssertionError("Expected complete client frame"); }
        @Override public synchronized void write(byte[] frame) throws IOException {
            check(frame.length >= 6 && (frame[1] & 128) != 0, "Invalid outgoing frame");
            int h = (frame[1] & 127) == 126 ? 4 : 2;
            int n = frame.length - h - 4;
            check(n >= 0 && n <= 8192, "Outgoing frame limit");
            // Forward the actual production frame first; a failed write must not count.
            target.write(frame); target.flush();
            if ((frame[0] & 15) == 1) {
                byte[] raw = new byte[n];
                for (int i = 0; i < n; i++) raw[i] = (byte)(frame[h + 4 + i] ^ frame[h + (i & 3)]);
                Map<String, Object> json = WatchJson.parse(new String(raw, StandardCharsets.UTF_8));
                if ("request".equals(json.get("type"))) {
                    if ("engine.capabilities".equals(json.get("op"))) capabilities++;
                    else if ("session.watch".equals(json.get("op"))) watches++;
                    else unexpected++;
                } else if ("watchAck".equals(json.get("type"))) acks++;
                else if ("watchClose".equals(json.get("type"))) closes++;
                else unexpected++;
            } else control++;
            notifyAll();
        }
        @Override public void flush() throws IOException { target.flush(); }
        synchronized void await(int watches, int acknowledgements) throws InterruptedException {
            long deadline = now() + 5000;
            while (true) {
                check(capabilities == 1 && this.watches <= watches && acks <= acknowledgements && unexpected == 0, "Unexpected wire request");
                if (this.watches == watches && acks == acknowledgements) return;
                long remaining = deadline - now();
                check(remaining > 0, "Missing watch or ACK frame");
                wait(remaining);
            }
        }
    }

    private static final class Connections extends SocketFactory {
        int count;
        @Override public Socket createSocket() { count++; return new Socket(); }
        @Override public Socket createSocket(String h, int p) { throw new AssertionError(); }
        @Override public Socket createSocket(String h, int p, InetAddress a, int l) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress a, int p) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress a, int p, InetAddress b, int l) { throw new AssertionError(); }
    }

    private static final class Fixture implements AutoCloseable {
        final Process process;
        final BufferedReader input;
        final BufferedWriter output;
        final URI origin;
        final String pin, token, first, instance;
        Fixture(String[] command) throws Exception {
            ProcessBuilder builder = new ProcessBuilder(command);
            builder.environment().put("CASSIST_SYNTHETIC_WATCH_TEST", "1");
            builder.redirectError(ProcessBuilder.Redirect.DISCARD);
            process = builder.start();
            input = process.inputReader(StandardCharsets.UTF_8); output = process.outputWriter(StandardCharsets.UTF_8);
            try {
                String line = marker("WATCH_FIXTURE ");
                var fields = WatchJson.parse(line);
                origin = URI.create((String)fields.get("origin"));
                check(origin.getScheme().equals("https") && origin.getHost().equals("127.0.0.1"), "Fixture must be loopback");
                pin = (String)fields.get("pin"); token = (String)fields.get("token"); first = (String)fields.get("first"); instance = (String)fields.get("instance");
            } catch (Exception | AssertionError error) { process.destroyForcibly(); throw error; }
        }
        String marker(String prefix) throws IOException {
            for (String line; (line = input.readLine()) != null;) {
                int at = line.indexOf(prefix);
                if (at >= 0) return line.substring(at + prefix.length());
            }
            throw new IOException("Synthetic Rust fixture exited before expected marker");
        }
        void command(String command) throws IOException { output.write(command); output.newLine(); output.flush(); marker("WATCH_OK"); }
        @Override public void close() {
            try { command("stop"); check(process.waitFor(5, TimeUnit.SECONDS) && process.exitValue() == 0, "Fixture failed"); }
            catch (InterruptedException ex) { Thread.currentThread().interrupt(); throw new AssertionError("Fixture interrupted"); }
            catch (IOException ex) { throw new AssertionError("Fixture did not stop"); }
            finally { if (process.isAlive()) process.destroyForcibly(); }
        }
    }

    private static final class Running implements AutoCloseable {
        final WatchSocket socket = new WatchSocket();
        final Counts counts;
        final BlockingQueue<Object> observations = new ArrayBlockingQueue<>(8);
        final FutureTask<Void> run;
        final Thread reader;
        Running(Fixture fixture, Connections connections, String prefer) throws Exception {
            boolean echo = socket.open(connections, InetAddress.getByName("127.0.0.1"), fixture.origin.getHost(), fixture.origin.getRawAuthority(), fixture.origin.getPort(), fixture.pin, fixture.token);
            check(echo, "Real engine did not negotiate watch");
            var field = WatchSocket.class.getDeclaredField("output"); field.setAccessible(true);
            counts = new Counts((OutputStream)field.get(socket)); field.set(socket, counts);
            run = new FutureTask<>(() -> {
                new SessionWatch(socket, EngineWatchTest::now, new SessionWatch.Consumer() {
                    public String sessions(List<String> ids) {
                        check(observations.offer(ids), "Unexpected snapshot burst");
                        return ids.contains(prefer) ? prefer : ids.size() == 1 ? ids.get(0) : null;
                    }
                    public void detail(SessionWatch.Detail value) { check(observations.offer(value), "Unexpected snapshot burst"); }
                }).run(true, fixture.instance, i -> check(i.equals(fixture.instance), "Wrong instance"));
                return null;
            });
            reader = new Thread(run, "real-engine-watch"); reader.setDaemon(true); reader.start();
        }
        @SuppressWarnings("unchecked") List<String> sessions() throws InterruptedException {
            Object item = observations.poll(5, TimeUnit.SECONDS);
            check(item instanceof List<?>, "Expected visible session snapshot"); return (List<String>)item;
        }
        void detail(int queue) throws InterruptedException {
            Object item = observations.poll(5, TimeUnit.SECONDS);
            check(item instanceof SessionWatch.Detail, "Expected detail snapshot");
            var detail = (SessionWatch.Detail)item;
            check(detail.state().equals("stopped") && detail.queue().size() == queue && detail.observedUntil() == 0, "Wrong synthetic detail");
        }
        void wires(int watches, int acks) throws InterruptedException {
            counts.await(watches, acks);
        }
        void quiet(long duration) throws InterruptedException {
            var before = counts.snapshot();
            check(observations.poll(duration, TimeUnit.MILLISECONDS) == null, "Unexpected quiet-period update");
            check(!run.isDone() && before.equals(counts.snapshot()), "Quiet watch closed or emitted traffic");
        }
        void ended() throws Exception {
            try { run.get(5, TimeUnit.SECONDS); }
            catch (ExecutionException ended) { check(ended.getCause() instanceof IOException, "Unexpected watch failure"); }
            check(observations.isEmpty(), "Protected event after revocation");
        }
        @Override public void close() { socket.close(); try { reader.join(6000); check(!reader.isAlive(), "Reader leaked"); } catch (InterruptedException failure) { Thread.currentThread().interrupt(); throw new AssertionError("Interrupted"); } }
    }

    public static void main(String[] command) throws Exception {
        Connections connections = new Connections();
        try (Fixture fixture = new Fixture(command)) {
            try (Running watch = new Running(fixture, connections, fixture.first)) {
                check(watch.sessions().equals(List.of(fixture.first)), "Wrong initial visibility"); watch.detail(0); watch.wires(2, 2);
                watch.quiet(QUIET_MS);
                fixture.command("hidden-add"); watch.quiet(1500);
                fixture.command("enqueue"); watch.detail(1); watch.wires(2, 3);
                fixture.command("visible-add"); List<String> visible = watch.sessions();
                check(visible.size() == 2 && visible.contains(fixture.first), "Share did not update visibility"); watch.wires(2, 4);
                check(connections.count == 1, "Unexpected secondary connection");
            }
            try (Running watch = new Running(fixture, connections, fixture.first)) {
                check(watch.sessions().size() == 2, "Fresh snapshot missing session"); watch.detail(1); watch.wires(2, 2);
                fixture.command("revoke"); watch.ended();
                check(connections.count == 2, "Revocation opened another connection");
            }
            try (WatchSocket denied = new WatchSocket()) {
                try { denied.open(connections, InetAddress.getByName("127.0.0.1"), fixture.origin.getHost(), fixture.origin.getRawAuthority(), fixture.origin.getPort(), fixture.pin, fixture.token); throw new AssertionError("Revoked bearer admitted"); }
                catch (WatchSocket.Rejected rejection) { check(rejection.status == 401 || rejection.status == 403, "Unexpected revocation response"); }
            }
            check(connections.count == 3, "Connection count mismatch");
        }
        System.out.println("Real engine JVM watch integration passed: idle >60s; hidden edit; detail/list transitions; revocation; no additional status requests.");
    }
}
