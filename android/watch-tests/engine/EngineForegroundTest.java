package app.cassist.android;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import java.util.concurrent.*;
import javax.net.SocketFactory;
import javax.net.ssl.SSLException;

/** Production JVM client against the actual foreground executable, with no catalogues. */
public final class EngineForegroundTest {
    private static final String MARKER = "FOREGROUND_FIXTURE ";
    private static final long LIMIT = 8;

    private static void check(boolean valid, String message) { if (!valid) throw new AssertionError(message); }

    private record Pair(URI origin, String pin, String bearer, String instance) {}
    private record Handoff(byte[] envelope, byte[] wrongPin) {}

    private static final class Fixture implements AutoCloseable {
        final Process process;
        final Reader input;
        Fixture(String[] command) throws IOException {
            var builder = new ProcessBuilder(command);
            builder.environment().put("CASSIST_SYNTHETIC_FOREGROUND_TEST", "1");
            builder.redirectError(ProcessBuilder.Redirect.DISCARD);
            process = builder.start();
            input = process.inputReader(StandardCharsets.UTF_8);
        }
        private Handoff readPair() throws IOException {
            for (int line=0; line<12; line++) {
                var raw = new StringBuilder();
                for (int n=0; ;n++) {
                    int ch = input.read();
                    if (ch < 0 || n > 2048) throw new IOException("Invalid foreground fixture reply");
                    if (ch == '\n') break;
                    raw.append((char)ch);
                }
                String value = raw.toString();
                // libtest can prefix its test name on the first marker line.
                int start = value.indexOf(MARKER);
                if (start < 0) continue;
                var fields = WatchJson.parse(value.substring(start+MARKER.length()));
                check(fields.keySet().equals(Set.of("envelope")), "Wrong fixture fields");
                var env = WatchJson.obj(fields.get("envelope"));
                check(env.keySet().equals(Set.of("version", "origin", "spkiSha256", "grant")), "Wrong envelope fields");
                WatchJson.number(env.get("version"), 1, 1);
                URI origin = URI.create((String)env.get("origin"));
                check("https".equals(origin.getScheme()) && "127.0.0.1".equals(origin.getHost()) && origin.getPort()>0,
                        "Expected synthetic loopback origin");
                String pin = (String)env.get("spkiSha256"), grant = (String)env.get("grant");
                check(pin.matches("[A-Za-z0-9_-]{43}") && grant.matches("[A-Za-z0-9_-]{43}"), "Wrong secret encoding");
                byte[] wrong = Base64.getUrlDecoder().decode(pin);
                wrong[0] ^= 1;
                return new Handoff(envelope(origin, pin, grant), envelope(origin, Base64.getUrlEncoder().withoutPadding().encodeToString(wrong), grant));
            }
            throw new IOException("Missing foreground fixture reply");
        }
        Handoff pair() throws Exception {
            var task = new FutureTask<>(this::readPair);
            var reader = new Thread(task, "Synthetic foreground fixture reader");
            reader.setDaemon(true);
            reader.start();
            return task.get(LIMIT, TimeUnit.SECONDS);
        }
        void restart() throws IOException {
            process.getOutputStream().write('R');
            process.getOutputStream().flush();
        }
        @Override public void close() {
            try {
                process.getOutputStream().close();
                check(process.waitFor(LIMIT, TimeUnit.SECONDS) && process.exitValue()==0, "Foreground fixture did not stop cleanly");
            } catch (IOException failure) {
                throw new AssertionError("Could not close foreground fixture pipe");
            } catch (InterruptedException failure) {
                Thread.currentThread().interrupt();
                throw new AssertionError("Interrupted closing foreground fixture");
            } finally {
                if (process.isAlive()) {
                    // The ordinary EOF path reaps the engine via the Rust supervisor.
                    // If that fixture itself hangs, kill its known descendants first.
                    for (var child : process.descendants().toList()) child.destroyForcibly();
                    process.destroyForcibly();
                    try { check(process.waitFor(2,TimeUnit.SECONDS), "Foreground fixture was not reaped"); }
                    catch (InterruptedException failure) { Thread.currentThread().interrupt(); }
                }
            }
        }
    }

    private static byte[] envelope(URI origin, String pin, String grant) {
        return ("{\"version\":1,\"origin\":\"" + origin + "\",\"spkiSha256\":\"" + pin + "\",\"grant\":\"" + grant + "\"}")
                .getBytes(StandardCharsets.US_ASCII);
    }

    private static final class Network extends SocketFactory {
        int sockets;
        @Override public Socket createSocket() { sockets++; return new Socket(); }
        @Override public Socket createSocket(String h, int p) { throw new AssertionError(); }
        @Override public Socket createSocket(String h, int p, InetAddress a, int q) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress a, int p) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress a, int p, InetAddress b, int q) { throw new AssertionError(); }
    }

    private static boolean open(WatchSocket socket, Network network, Pair pair, String pin,
                                WatchSocket.Verified verified) throws Exception {
        return socket.open(network, InetAddress.getByName("127.0.0.1"), "127.0.0.1", pair.origin().getRawAuthority(),
                pair.origin().getPort(), pin, pair.bearer(), true, verified);
    }

    private static void wrongPin(Pair pair) throws Exception {
        byte[] wrong = Base64.getUrlDecoder().decode(pair.pin());
        wrong[0] ^= 1;
        var network = new Network();
        try (var socket = new WatchSocket()) {
            try {
                open(socket,network,pair,Base64.getUrlEncoder().withoutPadding().encodeToString(wrong),
                        () -> { throw new AssertionError("Wrong pin reached pre-bearer boundary"); });
                throw new AssertionError("Wrong pin accepted");
            } catch (SSLException expected) { check(!socket.isOpen(), "Invalid TLS socket retained"); }
        }
        check(network.sockets==1, "Pin failure opened a fallback socket");
    }

    private static Pair redeem(Handoff handoff) throws Exception {
        var network = new Network();
        var binding = new DirectLocalSession.Binding(network, InetAddress.getByName("127.0.0.1"));
        try {
            try (var client = new PairingClient(binding)) {
                try { client.redeemTrustedEnvelope(handoff.wrongPin()); throw new AssertionError("Wrong pin accepted"); }
                catch (PairingClient.Failure refused) { check(refused.outcome == PairingClient.Failure.Outcome.UNAVAILABLE, "Pin refusal not proved before send"); }
            }
            PairingClient.Credential credential;
            try (var client = new PairingClient(binding)) {
                credential = client.redeemTrustedEnvelope(handoff.envelope());
                try { client.redeemTrustedEnvelope(handoff.envelope()); throw new AssertionError("One-shot pairing client replayed"); }
                catch (PairingClient.Failure refused) { check(refused.outcome == PairingClient.Failure.Outcome.UNAVAILABLE, "Wrong repeat outcome"); }
            }
            check("read".equals(credential.permission), "Unexpected credential permission");
            try (var client = new PairingClient(binding)) {
                try { client.redeemTrustedEnvelope(handoff.envelope()); throw new AssertionError("Consumed grant issued twice"); }
                catch (PairingClient.Failure refused) { check(refused.outcome == PairingClient.Failure.Outcome.DENIED, "Wrong consumed-grant outcome"); }
            }
            check(network.sockets == 3, "Pairing refusal retried or used a fallback");
            check(credential.engineInstance != null, "Missing authenticated instance anchor");
            return new Pair(credential.origin, credential.pin, credential.bearer, credential.engineInstance);
        } finally { Arrays.fill(handoff.envelope(), (byte) 0); Arrays.fill(handoff.wrongPin(), (byte) 0); }
    }

    private static void rejectedBearer(Pair pair) throws Exception {
        var network = new Network();
        try (var socket = new WatchSocket()) {
            boolean[] verified = {false};
            try {
                open(socket,network,pair,pair.pin(),() -> verified[0]=true);
                throw new AssertionError("Old bearer accepted after restart");
            } catch (WatchSocket.Rejected expected) {
                check(verified[0] && expected.status==401 && !socket.isOpen(), "Expected post-TLS WSS authentication denial");
            }
        }
        check(network.sockets==1, "Stale bearer opened a fallback socket");
    }

    private static void unsupported(Pair pair, String instance, String code) throws Exception {
        var network = new Network();
        try (var socket = new WatchSocket()) {
            boolean echo = open(socket, network, pair, pair.pin(), () -> {});
            check(!echo && !socket.commandsEcho() && !socket.audioDetailEcho(), "Unexpected foreground feature negotiation");
            var session = new SessionWatch(socket, () -> System.nanoTime()/1_000_000, new SessionWatch.Consumer() {
                public String sessions(List<String> ids) { throw new AssertionError("Unexpected foreground list"); }
                public void detail(SessionWatch.Detail detail) { throw new AssertionError("Unexpected foreground detail"); }
            });
            try {
                session.run(echo, Objects.requireNonNull(instance), ignored -> { throw new AssertionError("Unsupported startup became ready"); });
                throw new AssertionError("Expected foreground startup refusal");
            } catch (SessionWatch.End expected) {
                check(code.equals(expected.code) && !socket.isOpen(), "Unexpected foreground startup outcome");
            }
        }
        check(network.sockets==1, "Unsupported startup opened a fallback socket");
    }

    public static void main(String[] command) {
        try (var fixture = new Fixture(command)) {
            Pair first = redeem(fixture.pair());
            wrongPin(first);
            unsupported(first, first.instance(), "capability_unsupported");
            fixture.restart();
            Pair fresh = redeem(fixture.pair());
            check(first.origin().equals(fresh.origin()) && first.pin().equals(fresh.pin()) &&
                    !first.instance().equals(fresh.instance()), "Unexpected foreground identity after reboot");
            rejectedBearer(first);
            unsupported(fresh, first.instance(), "instance_changed");
            unsupported(fresh, fresh.instance(), "capability_unsupported");
        } catch (Exception | AssertionError failure) {
            // Do not print exceptions, pipe contents, addresses or credentials.
            throw new AssertionError("Synthetic foreground JVM lifecycle failed ("+failure.getClass().getSimpleName()+")");
        }
        System.out.println("Real Linux foreground and production JVM pairing, WSS startup/restart passed (optional capabilities unavailable).");
    }
}
