package app.cassist.android;

import java.io.BufferedInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.net.Inet6Address;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.URI;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.SecureRandom;
import java.util.Arrays;
import java.util.Base64;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;

/** One explicit v1 redemption on one selected LAN; no discovery trust or session startup. */
final class PairingClient implements AutoCloseable {
    private static final String SECRET = "[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]";
    private static final long RECOVERY_NS = TimeUnit.SECONDS.toNanos(60);
    private static final int MAX_RESPONSE = 4096;
    private static final SecureRandom RANDOM = new SecureRandom();
    private static final ScheduledThreadPoolExecutor TIMEOUT = new ScheduledThreadPoolExecutor(1, task -> {
        var thread = new Thread(task, "Cassist pairing deadlines");
        thread.setDaemon(true);
        return thread;
    });
    static { TIMEOUT.setRemoveOnCancelPolicy(true); }

    static final class Credential {
        final URI origin;
        final String pin, controllerId, bearer, permission, engineInstance;
        final long expiresAtUnixSeconds;
        private Credential(URI origin, String pin, String controllerId, String bearer, String permission, long expiresAtUnixSeconds, String engineInstance) {
            this.origin = origin;
            this.pin = pin;
            this.controllerId = controllerId;
            this.bearer = bearer;
            this.permission = permission;
            this.expiresAtUnixSeconds = expiresAtUnixSeconds;
            this.engineInstance = engineInstance;
        }
    }

    static final class Failure extends IOException {
        private static final long serialVersionUID = 1L;
        enum Outcome { UNAVAILABLE, DENIED, UNCERTAIN }
        final Outcome outcome;
        private Failure(Outcome outcome) { super("Pairing " + outcome.name().toLowerCase(Locale.ROOT)); this.outcome = outcome; }
    }

    private final DirectLocalSession.Binding binding;
    private Socket active;
    private boolean started, closed;
    private long firstSend;

    PairingClient(DirectLocalSession.Binding binding) {
        this.binding = java.util.Objects.requireNonNull(binding);
        InetAddress address = binding.address();
        byte[] ip = address.getAddress();
        int a = ip[0] & 255, b = ip[1] & 255;
        if (!address.isLoopbackAddress() && !address.isLinkLocalAddress() &&
                !(ip.length == 4 ? a == 10 || a == 172 && b >= 16 && b <= 31 || a == 192 && b == 168 : (a & 254) == 252))
            throw new IllegalArgumentException("Pairing requires a local address");
    }

    /** Blocking worker operation. Caller supplies separately authenticated envelope bytes, not raw QR text. */
    Credential redeemTrustedEnvelope(byte[] authenticated) throws Failure {
        synchronized (this) {
            if (started || closed) throw new Failure(Failure.Outcome.UNAVAILABLE);
            started = true;
        }
        byte[] nonce = new byte[32], body = null;
        try {
            if (authenticated == null || authenticated.length == 0 || authenticated.length > 1024)
                throw new Failure(Failure.Outcome.UNAVAILABLE);
            var envelope = decode(authenticated);
            if (!envelope.keySet().equals(Set.of("version", "origin", "spkiSha256", "grant")))
                throw new Failure(Failure.Outcome.UNAVAILABLE);
            WatchJson.number(envelope.get("version"), 1, 1);
            URI origin = origin(WatchJson.string(envelope.get("origin"), "https://[a-z0-9.\\[\\]:-]+"));
            String pin = WatchJson.string(envelope.get("spkiSha256"), SECRET);
            String grant = WatchJson.string(envelope.get("grant"), SECRET);
            RANDOM.nextBytes(nonce);
            body = ("{\"grant\":\"" + grant + "\",\"retryNonce\":\"" +
                    Base64.getUrlEncoder().withoutPadding().encodeToString(nonce) + "\"}").getBytes(StandardCharsets.US_ASCII);
            boolean ambiguous = false;
            long notBefore = System.nanoTime();
            for (;;) {
                if (!waitUntil(notBefore)) throw exhausted(ambiguous);
                var sent = new boolean[1];
                try {
                    var response = exchange(origin, pin, body, sent);
                    if (response.status == 403) throw new Failure(ambiguous ? Failure.Outcome.UNCERTAIN : Failure.Outcome.DENIED);
                    if (response.status == 429 || response.status == 503) {
                        notBefore = System.nanoTime() + TimeUnit.SECONDS.toNanos(response.delay);
                        continue;
                    }
                    if (response.status != 201) throw new Failure(response.status < 400 || response.status >= 500 || ambiguous
                            ? Failure.Outcome.UNCERTAIN : Failure.Outcome.UNAVAILABLE);
                    Credential credential;
                    try {
                        var receipt = decode(response.body);
                        WatchJson.string(receipt.get("tokenType"), "Bearer");
                        String instance = receipt.containsKey("engineInstance")
                                ? WatchJson.string(receipt.get("engineInstance"), "[A-Za-z0-9_-]{21}[AQgw]") : null;
                        credential = new Credential(origin, pin, WatchJson.string(receipt.get("controllerId"), "[A-Za-z0-9_-]{1,64}"),
                                WatchJson.string(receipt.get("accessToken"), SECRET), WatchJson.string(receipt.get("permission"), "read|control"),
                                WatchJson.number(receipt.get("expiresAtUnixSeconds"), 1, 9_007_199_254_740_991L), instance);
                    } finally { Arrays.fill(response.body, (byte) 0); }
                    synchronized (this) {
                        if (closed || remaining() <= 0) throw new Failure(Failure.Outcome.UNCERTAIN);
                        return credential;
                    }
                } catch (Failure terminal) { throw terminal; }
                catch (EOFException | java.net.SocketException | java.net.SocketTimeoutException interrupted) {
                    if (!sent[0] && !ambiguous) throw exhausted(false);
                    ambiguous = true;
                    notBefore = System.nanoTime() + TimeUnit.SECONDS.toNanos(1);
                } catch (IOException | GeneralSecurityException | IllegalArgumentException invalid) {
                    throw exhausted(ambiguous || sent[0]);
                }
            }
        } catch (Failure terminal) { throw terminal; }
        catch (IOException | IllegalArgumentException malformed) { throw exhausted(false); }
        finally {
            Arrays.fill(nonce, (byte) 0);
            if (body != null) Arrays.fill(body, (byte) 0);
            close();
        }
    }

    private record Response(int status, byte[] body, int delay) {}

    private Response exchange(URI origin, String pin, byte[] body, boolean[] sent) throws IOException, GeneralSecurityException {
        int port = origin.getPort() < 0 ? 443 : origin.getPort();
        String host = origin.getHost();
        var raw = binding.network().createSocket();
        try (raw) {
            synchronized (this) {
                if (closed) throw new IOException("Pairing cancelled");
                active = raw;
            }
            var timer = TIMEOUT.schedule(() -> closeSocket(raw), Math.min(remaining(), TimeUnit.SECONDS.toNanos(5)), TimeUnit.NANOSECONDS);
            try {
                raw.connect(new InetSocketAddress(binding.address(), port), 3000);
                try (var tls = WatchSocket.verifiedTls(raw, host, port, pin)) {
                    var out = tls.getOutputStream();
                    synchronized (this) {
                        if (closed || remaining() <= 0) throw new IOException("Pairing cancelled");
                        if (firstSend == 0) firstSend = System.nanoTime();
                        sent[0] = true;
                    }
                    out.write(("POST /v1/pairing HTTP/1.1\r\nHost: " + origin.getRawAuthority() +
                            "\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: " + body.length + "\r\n\r\n")
                            .getBytes(StandardCharsets.US_ASCII));
                    out.write(body);
                    out.flush();
                    return response(new BufferedInputStream(tls.getInputStream(), 4096));
                }
            } finally { timer.cancel(false); }
        } finally { synchronized (this) { if (active == raw) active = null; } }
    }

    private static Response response(InputStream in) throws IOException {
        int[] budget = {8192};
        String status = line(in, budget);
        if (!status.matches("HTTP/1\\.1 [1-5][0-9]{2}( [ -~]*)?")) throw new IOException("Invalid pairing response");
        int code = Integer.parseInt(status.substring(9, 12));
        // Do not reclassify an explicit status as lost transport if its
        // diagnostics are truncated. Retry statuses must supply a complete
        // header block so the retry hint cannot be hidden by truncation.
        if (code != 201 && code != 429 && code != 503) return new Response(code, null, 0);
        try { return responseHeaders(in, budget, code); }
        catch (EOFException | java.net.SocketException | java.net.SocketTimeoutException interrupted) {
            if (code == 201) throw interrupted;
            throw new IOException("Incomplete pairing retry response");
        }
    }

    private static Response responseHeaders(InputStream in, int[] budget, int code) throws IOException {
        Map<String, String> headers = new HashMap<>();
        for (String h; !(h = line(in, budget)).isEmpty();) {
            int i = h.indexOf(':');
            if (i <= 0 || !h.substring(0, i).matches("[!#$%&'*+.^_`|~0-9A-Za-z-]+") || headers.size() >= 32 ||
                    headers.put(h.substring(0, i).toLowerCase(Locale.ROOT), h.substring(i + 1).trim()) != null)
                throw new IOException("Invalid pairing headers");
        }
        if (headers.containsKey("content-encoding") || headers.containsKey("transfer-encoding") || headers.containsKey("set-cookie") ||
                headers.containsKey("location")) throw new IOException("Unsupported pairing response");
        String length = headers.getOrDefault("content-length", "");
        if (!length.matches("[0-9]{1,4}") || Integer.parseInt(length) > MAX_RESPONSE)
            throw new IOException("Invalid pairing response length");
        if (code == 201 && !"application/json".equalsIgnoreCase(headers.get("content-type"))) throw new IOException("Invalid pairing type");
        int delay = 1;
        if (code == 429 || code == 503) {
            String after = headers.getOrDefault("retry-after", "");
            if (!after.matches("[0-9]{1,6}")) throw new IOException("Invalid pairing retry hint");
            delay = Math.max(1, Math.min(60, Integer.parseInt(after)));
        }
        // Once a pinned peer sends a complete rejection head, truncating its
        // diagnostics cannot turn a proved denial into a retryable lost receipt.
        if (code != 201) return new Response(code, null, delay);
        byte[] reply = new byte[Integer.parseInt(length)];
        try {
            new java.io.DataInputStream(in).readFully(reply);
            return new Response(code, reply, delay);
        } catch (IOException failure) {
            Arrays.fill(reply, (byte) 0);
            throw failure;
        }
    }

    private static String line(InputStream in, int[] budget) throws IOException {
        var text = new StringBuilder();
        while (budget[0]-- > 0) {
            int c = in.read();
            if (c < 0) throw new EOFException();
            if (c == '\r' && budget[0]-- > 0) {
                c = in.read();
                if (c == '\n') return text.toString();
                if (c < 0) throw new EOFException();
                break;
            }
            if (c < 32 || c > 126) break;
            text.append((char) c);
        }
        throw new IOException("Invalid pairing header line");
    }

    private static Map<String, Object> decode(byte[] bytes) throws IOException {
        return WatchJson.parse(StandardCharsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(bytes)).toString());
    }

    // Fail closed for IDNA A-labels until an IDNA2008 validator is supplied.
    private static URI origin(String text) throws IOException {
        URI uri = URI.create(text);
        String name = uri.getHost();
        int port = uri.getPort();
        if (name == null || port == 0 || port == 443 || port > 65535 || !text.equals("https://" + name + (port < 0 ? "" : ":" + port)))
            throw new IOException("Invalid pairing origin");
        if (name.startsWith("[")) {
            InetAddress ip = InetAddress.getByName(name);
            if (!(ip instanceof Inet6Address) || !name.equals("[" + ipv6(ip.getAddress()) + "]")) throw new IOException("Invalid pairing origin");
        } else if (name.matches("[0-9.]+")) {
            String[] parts = name.split("\\.", -1);
            if (parts.length != 4) throw new IOException("Invalid pairing origin");
            for (String part : parts)
                if (!part.matches("0|[1-9][0-9]{0,2}") || Integer.parseInt(part) > 255) throw new IOException("Invalid pairing origin");
        } else {
            String[] labels = name.split("\\.", -1);
            if (name.length() > 253 || labels[labels.length - 1].matches("[0-9]+|0x[0-9a-f]+")) throw new IOException("Invalid pairing origin");
            for (String label : labels)
                if (label.startsWith("xn--") || !label.matches("[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?"))
                    throw new IOException("Invalid pairing origin");
        }
        return uri;
    }

    private static String ipv6(byte[] bytes) {
        int[] groups = new int[8];
        int start = -1, longest = 1;
        for (int i = 0; i < groups.length; i++) groups[i] = ((bytes[2*i] & 255) << 8) | (bytes[2*i+1] & 255);
        for (int i = 0; i < groups.length;) {
            if (groups[i] != 0) { i++; continue; }
            int j = i + 1;
            while (j < groups.length && groups[j] == 0) j++;
            if (j - i > longest) { longest = j - i; start = i; }
            i = j;
        }
        var text = new StringBuilder();
        for (int i = 0; i < groups.length; i++) {
            if (i == start) { text.append("::"); i += longest - 1; continue; }
            if (i > 0 && text.charAt(text.length() - 1) != ':') text.append(':');
            text.append(Integer.toHexString(groups[i]));
        }
        return text.toString();
    }

    private long remaining() { return firstSend == 0 ? RECOVERY_NS : firstSend + RECOVERY_NS - System.nanoTime(); }

    private synchronized boolean waitUntil(long next) {
        while (!closed) {
            long until = next - System.nanoTime(), left = remaining();
            if (left <= 0 || until >= left) return false;
            if (until <= 0) return true;
            try { TimeUnit.NANOSECONDS.timedWait(this, until); }
            catch (InterruptedException interrupted) { Thread.currentThread().interrupt(); return false; }
        }
        return false;
    }

    private static Failure exhausted(boolean ambiguous) {
        return new Failure(ambiguous ? Failure.Outcome.UNCERTAIN : Failure.Outcome.UNAVAILABLE);
    }

    private static void closeSocket(Socket socket) { if (socket != null) try { socket.close(); } catch (IOException ignored) {} }

    @Override public void close() {
        Socket socket;
        synchronized (this) { closed = true; socket = active; active = null; notifyAll(); }
        closeSocket(socket);
    }
}
