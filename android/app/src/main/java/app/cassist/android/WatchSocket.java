package app.cassist.android;

import java.io.BufferedInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ProtocolException;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import java.util.ArrayList;
import java.util.Base64;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;
import javax.net.SocketFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLParameters;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.X509TrustManager;

/** One native direct socket, I/O confined to the watch reader except for cancellation. */
final class WatchSocket implements AutoCloseable {
    private boolean commands;
    private boolean audioDetail;
    boolean commandsEcho() { return commands; }
    boolean audioDetailEcho() { return audioDetail; }
    boolean isOpen() { var selected = binding; return !closed && (selected == null || selected.valid()); }
    private final java.util.function.LongSupplier nanos;
    WatchSocket() { this(System::nanoTime); }
    /** <code>nanos</code> is a monotonic clock. The deadlines do not use it. */
    WatchSocket(java.util.function.LongSupplier nanos) { this.nanos = nanos; }
    static final int MAX_INPUT = 68 * 1024;
    private static final String SUBPROTOCOL = "cassist.app.v1";
    private static final SecureRandom RANDOM = new SecureRandom();
    private static final ScheduledThreadPoolExecutor TIMERS = new ScheduledThreadPoolExecutor(1, task -> {
        Thread thread = new Thread(task, "Cassist WSS deadlines");
        thread.setDaemon(true);
        return thread;
    });
    static { TIMERS.setRemoveOnCancelPolicy(true); }

    private volatile Socket raw;
    private volatile boolean closed;
    private volatile DirectLocalSession.Binding.Transport transport;
    private volatile DirectLocalSession.Binding binding;
    private SSLSocket tls;
    private BufferedInputStream input;
    private OutputStream output;
    private volatile boolean offered, abandoned; // The credentials may have left; nobody wants this any more.
    private long firstByteNanos;
    private int controlLimit, controls; // 0: no limit
    private boolean saidGoodbye; // guarded by this
    private long controlsSince;
    private final byte[] message = new byte[MAX_INPUT];
    private final byte[] control = new byte[125];

    static final class Rejected extends IOException {
        private static final long serialVersionUID = 1L;
        final int status;
        Rejected(int status) { super("WebSocket upgrade rejected"); this.status = status; }
    }

    /** A complete refusal of the player's upgrade, exactly as the contract defines it. */
    static final class Refused extends IOException {
        private static final long serialVersionUID = 1L;
        final int status;
        final long retryAfterMs;
        /** Why this device has no access for now, in a word of the engine, or null if it did not say that. */
        final String noAccess;
        private Refused(int status, long retryAfterMs, String noAccess) {
            super("Player upgrade refused");
            this.status = status;
            this.retryAfterMs = retryAfterMs;
            this.noAccess = noAccess;
        }
    }

    /** The peer did not prove that it is the paired engine. Nothing was sent to it. */
    static final class Unproven extends IOException {
        private static final long serialVersionUID = 1L;
        private Unproven() { super("Engine identity not verified"); }
    }

    /** It is the right engine at the right address, but the dates of its certificate do not fit: one of the two clocks is wrong. */
    static final class WrongDates extends CertificateException {
        private static final long serialVersionUID = 1L;
        private WrongDates() { super("Engine certificate not valid now"); }
    }

    static final class Pin implements X509TrustManager {
        private final byte[] bytes;
        private final boolean datesLater;
        /** With <code>datesLater</code>: the dates do not fit. The caller must refuse the connection. */
        private volatile boolean wrongDates;
        Pin(String pin) { this(pin, false); }
        /** @param datesLater the handshake goes on, so that it is known first whether the peer holds the key */
        private Pin(String pin, boolean datesLater) {
            this.datesLater = datesLater;
            if (!pin.matches("[A-Za-z0-9_-]{43}")) throw new IllegalArgumentException("Invalid pin");
            bytes = Base64.getUrlDecoder().decode(pin);
            if (!Base64.getUrlEncoder().withoutPadding().encodeToString(bytes).equals(pin))
                throw new IllegalArgumentException("Invalid pin");
        }
        @Override public X509Certificate[] getAcceptedIssuers() { return new X509Certificate[0]; }
        @Override public void checkClientTrusted(X509Certificate[] chain, String auth) throws CertificateException {
            throw new CertificateException("Client TLS certificate not supported");
        }
        @Override public void checkServerTrusted(X509Certificate[] chain, String auth) throws CertificateException {
            if (chain == null || chain.length == 0 || chain[0] == null) throw new CertificateException("Missing peer certificate");
            X509Certificate leaf = chain[0];
            if (leaf.getSubjectAlternativeNames() == null) throw new CertificateException("Missing peer SAN");
            try {
                if (!MessageDigest.isEqual(bytes, MessageDigest.getInstance("SHA-256").digest(leaf.getPublicKey().getEncoded())))
                    throw new CertificateException("Engine fingerprint mismatch");
            } catch (GeneralSecurityException ex) { throw new CertificateException("Engine identity not verified", ex); }
            try { leaf.checkValidity(); }
            catch (CertificateException dates) {
                if (!datesLater) throw dates;
                wrongDates = true;
            }
        }
    }

    // Caller passes canonical paired authority and an already-filtered LAN address from the same bound network.
    boolean open(SocketFactory network, InetAddress address, String host, String authority,
                 int port, String pin, String bearer) throws IOException, GeneralSecurityException {
        return open(network, address, host, authority, port, pin, bearer, true);
    }

    boolean open(SocketFactory network, InetAddress address, String host, String authority,
                 int port, String pin, String bearer, boolean offerAudioDetail) throws IOException, GeneralSecurityException {
        return open(network, address, host, authority, port, pin, bearer, offerAudioDetail, () -> {});
    }

    @FunctionalInterface interface Verified { void accept() throws IOException; }

    boolean open(SocketFactory network, InetAddress address, String host, String authority,
                 int port, String pin, String bearer, boolean offerAudioDetail, Verified verified)
            throws IOException, GeneralSecurityException {
        return open(network, address, host, authority, port, pin, bearer, offerAudioDetail, true, verified);
    }

    boolean open(SocketFactory network, InetAddress address, String host, String authority,
                 int port, String pin, String bearer, boolean offerAudioDetail, boolean offerWatch, Verified verified)
            throws IOException, GeneralSecurityException {
        return open(null, network, address, host, authority, port, pin, bearer, offerAudioDetail, offerWatch, verified);
    }

    boolean open(DirectLocalSession.Binding selected, String host, String authority,
                 int port, String pin, String bearer, boolean offerAudioDetail, boolean offerWatch, Verified verified)
            throws IOException, GeneralSecurityException {
        return open(selected, selected.network(), selected.address(), host, authority, port, pin, bearer, offerAudioDetail, offerWatch, verified);
    }

    private boolean open(DirectLocalSession.Binding selected, SocketFactory network, InetAddress address, String host, String authority,
                 int port, String pin, String bearer, boolean offerAudioDetail, boolean offerWatch, Verified verified)
            throws IOException, GeneralSecurityException {
        if (!bearer.matches("[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]")) throw protocol();
        binding = selected;
        requireLive();
        var held = selected == null ? null : selected.acquire();
        Socket bound = held == null ? network.createSocket() : held.socket();
        raw = bound;
        transport = held;
        ScheduledFuture<?> timeout = expireAfter(ConnectionRoutePolicy.PROBE_MS);
        try {
            requireLive();
            bound.connect(new InetSocketAddress(address, port), 3_000);
            requireLive();
            tls = verifiedTls(bound, host, port, pin);
            timeout.cancel(false);
            requireLive();
            verified.accept();
            timeout = expireAfter(ConnectionRoutePolicy.SETUP_MS);
            input = new BufferedInputStream(tls.getInputStream(), 4096);
            output = tls.getOutputStream();
            byte[] nonce = new byte[16];
            RANDOM.nextBytes(nonce);
            String key = Base64.getEncoder().encodeToString(nonce);
            byte[] upgrade = ("GET /v1/app HTTP/1.1\r\nHost: " + authority + "\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                    + "Sec-WebSocket-Key: " + key + "\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: " + SUBPROTOCOL
                      + "\r\n" + (offerWatch ? "Cassist-Session-Watch: 1\r\nCassist-Session-Commands: 1\r\n" : "")
                     + (offerAudioDetail ? "Cassist-Library-Audio-Detail: 1\r\n" : "")
                     + "Authorization: Bearer " + bearer + "\r\n\r\n").getBytes(StandardCharsets.US_ASCII);
            try { requireLive(); output.write(upgrade); }
            finally { java.util.Arrays.fill(upgrade, (byte)0); }
            requireLive();
            output.flush();
            boolean accepted = accept(key, offerAudioDetail, offerWatch);
            requireLive();
            return accepted;
        } catch (IOException | GeneralSecurityException | RuntimeException bad) {
            close();
            throw bad;
        } finally { timeout.cancel(false); }
    }

    void openPlayer(DirectLocalSession.Binding selected, LocalOrigin origin, String pin, String bearer,
                    java.util.function.Predicate<Socket> silence) throws IOException, GeneralSecurityException {
        openExtended(selected, origin, pin, bearer, silence, "Cassist-Local-Player");
    }

    /**
     * Offers one extension of the app protocol and no other. ProtocolException means that the proven
     * engine does not follow that contract; any other IOException, that it could not be reached.
     *
     * @param extension its header, such as Cassist-Local-Player
     * @param silence lets the kernel notice a vanished engine, or returns false if it cannot
     */
    void openExtended(DirectLocalSession.Binding selected, LocalOrigin origin, String pin, String bearer,
                      java.util.function.Predicate<Socket> silence, String extension) throws IOException, GeneralSecurityException {
        if (!bearer.matches("[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]")) throw new IllegalArgumentException("Invalid credential");
        origin.requireAddress(selected.address());
        binding = selected;
        requireLive();
        var held = selected.acquire();
        raw = held.socket();
        transport = held;
        ScheduledFuture<?> timeout = expireAfter(ConnectionRoutePolicy.PROBE_MS);
        try {
            requireLive();
            raw.connect(new InetSocketAddress(selected.address(), origin.port()), ConnectionRoutePolicy.PROBE_MS);
            boolean noticed = silence.test(raw);
            try { tls = verifiedTls(raw, origin.host(), origin.port(), pin); }
            catch (IOException failed) { throw unproven(failed) ? new Unproven() : failed; }
            timeout.cancel(false);
            requireLive();
            if (!noticed) throw protocol(); // Then the extension may not even be offered.
            timeout = expireAfter(ConnectionRoutePolicy.SETUP_MS);
            input = new BufferedInputStream(tls.getInputStream(), 4096);
            output = tls.getOutputStream();
            byte[] nonce = new byte[16];
            RANDOM.nextBytes(nonce);
            String key = Base64.getEncoder().encodeToString(nonce);
            byte[] upgrade = ("GET /v1/app HTTP/1.1\r\nHost: " + origin.authority() + "\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                    + "Sec-WebSocket-Key: " + key + "\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: " + SUBPROTOCOL
                    + "\r\n" + extension + ": 1\r\nAuthorization: Bearer " + bearer + "\r\n\r\n").getBytes(StandardCharsets.US_ASCII);
            offered = true;
            try {
                if (abandoned) throw new IOException("Socket cancelled");
                output.write(upgrade);
            } finally { java.util.Arrays.fill(upgrade, (byte) 0); }
            output.flush();
            acceptExtended(key, extension.toLowerCase(Locale.ROOT));
            controlLimit = 8;
            requireLive();
        } catch (IOException | GeneralSecurityException | RuntimeException bad) {
            close();
            throw bad;
        } finally { timeout.cancel(false); }
    }

    /**
     * Ends an opening from another thread. If the credentials have left already, the engine may hold
     * a place for this connection. So its answer may still come, for a short time.
     */
    void abandon(long millis) {
        abandoned = true;
        if (offered) expireAfter(millis); else close();
    }

    // Only our own checks of the certificate and of its signature say that this is another engine. An
    // alert or a hang-up of the peer proves nothing: it may just be restarting. A bad signature has no
    // type of its own: the JDK says "Invalid ... signature" and Android BAD_SIGNATURE. No alert has that word.
    static boolean unproven(Throwable failed) {
        for (Throwable cause = failed; cause != null; cause = cause.getCause())
            if (cause instanceof CertificateException || cause instanceof javax.net.ssl.SSLPeerUnverifiedException
                    || cause instanceof java.security.SignatureException || cause instanceof javax.net.ssl.SSLException
                    && String.valueOf(cause.getMessage()).toLowerCase(Locale.ROOT).contains("signature")) return true;
        return false;
    }

    private void acceptExtended(String key, String extension) throws IOException, GeneralSecurityException {
        int[] budget = {8192};
        String status = line(budget);
        if (!status.matches("HTTP/1\\.1 [1-5][0-9]{2}( .*)?")) throw protocol();
        int code = Integer.parseInt(status.substring(9, 12));
        Map<String, String> headers = new HashMap<>();
        for (String line; !(line = line(budget)).isEmpty();) {
            int colon = line.indexOf(':');
            if (colon <= 0 || headers.put(line.substring(0, colon).toLowerCase(Locale.ROOT), line.substring(colon + 1).trim()) != null)
                throw protocol();
        }
        if (code == 101) {
            if (!headers.keySet().equals(java.util.Set.of("connection", "upgrade", "sec-websocket-accept", "sec-websocket-protocol",
                    extension)) || !"1".equals(headers.get(extension))
                    || !acceptance(key).equals(headers.get("sec-websocket-accept")) || !SUBPROTOCOL.equals(headers.get("sec-websocket-protocol"))
                    || !"websocket".equalsIgnoreCase(headers.get("upgrade")) || !"upgrade".equalsIgnoreCase(headers.get("connection")))
                throw protocol();
            return;
        }
        String title = switch (code) {
            case 401 -> "Unauthenticated";
            case 429 -> "Rate limited";
            case 503 -> "Unavailable";
            default -> throw protocol();
        };
        String varying = code == 401 ? "www-authenticate" : "retry-after";
        String length = headers.get("content-length"), value = headers.get(varying);
        if (!headers.keySet().equals(java.util.Set.of("connection", "cache-control", "content-type", "content-length", varying))
                || !"close".equals(headers.get("connection")) || !"no-store".equals(headers.get("cache-control"))
                || !"application/problem+json".equals(headers.get("content-type"))
                || !length.matches("[1-9][0-9]{0,3}") || Integer.parseInt(length) > 1024
                || !value.matches(code == 401 ? "Bearer realm=\"cassist-local\"" : "[1-9][0-9]{0,4}")) throw protocol();
        byte[] body = new byte[Integer.parseInt(length)];
        fill(body, 0, body.length);
        var problem = WatchJson.parse(utf8(body, 0, body.length));
        long wait = code == 401 ? 0 : Long.parseLong(value);
        if (wait > 86_400) throw protocol();
        if (code == 503 && "/problems/no_access_now".equals(problem.get("type"))) {
            // The status and the type decide. To be stricter with the rest would stop this phone for good.
            throw new Refused(code, wait * 1000, problem.get("noAccess") instanceof String word && !word.isEmpty() ? word : "unknown");
        }
        WatchJson.fields(problem, "type", "title", "status");
        WatchJson.number(problem.get("status"), code, code);
        if (!title.equals(problem.get("title"))
                || !("/problems/" + title.toLowerCase(Locale.ROOT).replace(' ', '_')).equals(problem.get("type"))) throw protocol();
        throw new Refused(code, wait * 1000, null);
    }

    private static String acceptance(String key) throws GeneralSecurityException {
        return Base64.getEncoder().encodeToString(MessageDigest.getInstance("SHA-1").digest(
                (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").getBytes(StandardCharsets.US_ASCII)));
    }

    /** Says that this is the end. The caller bounds the time, and the reader waits for the peer's end. */
    void goodbye() {
        try { send(8, new byte[]{3, (byte) 232}, 2); } catch (IOException gone) { close(); }
    }

    /** Only for the reader, after goodbye(): returns when the peer has ended the connection. */
    void drain() {
        try { while (input.read(message) >= 0) { /* Nobody wants it any more. */ } }
        catch (IOException gone) { /* Also an end. */ }
    }

    /** Fresh handshake on an already connected, caller-owned socket. No application bytes. */
    /** Whether the certificate is for this name or address. */
    private static boolean names(X509Certificate leaf, String host) throws CertificateException, IOException {
        boolean literal = host.indexOf(':') >= 0 || host.matches("[0-9.]+");
        for (List<?> san : leaf.getSubjectAlternativeNames()) {
            if (san.size() < 2 || !(san.get(1) instanceof String name)) continue;
            if (!literal && Integer.valueOf(2).equals(san.get(0)) && host.equalsIgnoreCase(name)) return true;
            if (literal && Integer.valueOf(7).equals(san.get(0)) && name.matches("[0-9a-fA-F:.]+")
                    && InetAddress.getByName(host).equals(InetAddress.getByName(name))) return true;
        }
        return false;
    }

    static SSLSocket verifiedTls(Socket bound, String host, int port, String pin)
            throws IOException, GeneralSecurityException {
        return verifiedTls(bound, host, port, new Pin(pin));
    }

    /** The same check, but the dates come last, as {@link WrongDates}: only for a search, which sends nothing and ends here. */
    static void check(Socket bound, String host, int port, String pin) throws IOException, GeneralSecurityException {
        var peer = new Pin(pin, true);
        verifiedTls(bound, host, port, peer).close();
        if (peer.wrongDates) throw new WrongDates();
    }

    private static SSLSocket verifiedTls(Socket bound, String host, int port, Pin peer)
            throws IOException, GeneralSecurityException {
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(null, new X509TrustManager[]{peer}, RANDOM);
        SSLSocket tls = (SSLSocket) context.getSocketFactory().createSocket(bound, host, port, true);
        try {
            SSLParameters params = tls.getSSLParameters();
            params.setEndpointIdentificationAlgorithm("HTTPS");
            List<String> protocols = new ArrayList<>();
            for (String version : tls.getSupportedProtocols())
                if (version.equals("TLSv1.3") || version.equals("TLSv1.2")) protocols.add(version);
            params.setProtocols(protocols.toArray(new String[0]));
            List<String> ciphers = new ArrayList<>();
            for (String cipher : tls.getSupportedCipherSuites())
                if (cipher.matches("TLS_(AES_(128|256)_GCM_SHA(256|384)|CHACHA20_POLY1305_SHA256|ECDHE_(ECDSA|RSA)_WITH_(AES_(128|256)_GCM_SHA(256|384)|CHACHA20_POLY1305_SHA256))"))
                    ciphers.add(cipher);
            params.setCipherSuites(ciphers.toArray(new String[0]));
            tls.setSSLParameters(params);
            tls.startHandshake(); // Pin, SAN and certificate validity must pass before the bearer is written.
            var leaf = (X509Certificate) tls.getSession().getPeerCertificates()[0];
            if (!names(leaf, host)) throw new javax.net.ssl.SSLPeerUnverifiedException("Engine SAN mismatch");
            return tls;
        } catch (IOException | GeneralSecurityException | RuntimeException bad) {
            try { tls.close(); } catch (IOException ignored) {}
            throw bad;
        }
    }

    private boolean accept(String key, boolean offerAudioDetail, boolean offerWatch) throws IOException, GeneralSecurityException {
        int[] budget = {8192};
        String status = line(budget);
        if (!status.matches("HTTP/1\\.1 [1-5][0-9]{2}( .*)?")) throw protocol();
        int code = Integer.parseInt(status.substring(9, 12));
        if (code != 101) throw new Rejected(code);
        Map<String, String> headers = new HashMap<>();
        for (String line; !(line = line(budget)).isEmpty();) {
            int colon = line.indexOf(':');
            if (colon <= 0 || !line.substring(0, colon).matches("[!#$%&'*+.^_`|~0-9A-Za-z-]+")) throw protocol();
            String name = line.substring(0, colon).toLowerCase(Locale.ROOT);
            if (headers.put(name, line.substring(colon + 1).trim()) != null || headers.size() > 32) throw protocol();
        }
        if (!acceptance(key).equals(headers.get("sec-websocket-accept")) || !SUBPROTOCOL.equals(headers.get("sec-websocket-protocol"))
                || !"websocket".equalsIgnoreCase(headers.get("upgrade")) || !"upgrade".equalsIgnoreCase(headers.get("connection"))
                || headers.containsKey("sec-websocket-extensions") || headers.containsKey("set-cookie")
                || headers.containsKey("transfer-encoding") || headers.containsKey("content-length")) throw protocol();
        String watch = headers.get("cassist-session-watch");
        if (watch != null && (!offerWatch || !watch.equals("1"))) throw protocol();
        String command = headers.get("cassist-session-commands");
        if (command != null && (!offerWatch || !command.equals("1"))) throw protocol();
        commands = command != null;
        String detail = headers.get("cassist-library-audio-detail");
        if (detail != null && (!offerAudioDetail || !detail.equals("1"))) throw protocol();
        audioDetail = detail != null;
        return watch != null;
    }

    private String line(int[] budget) throws IOException {
        StringBuilder line = new StringBuilder();
        while (budget[0]-- > 0) {
            int c = next();
            if (c == '\r') {
                if (budget[0]-- <= 0 || next() != '\n') throw protocol();
                return line.toString();
            }
            if ((c < 32 && c != '\t') || c >= 127 || line.length() >= 1024) throw protocol();
            line.append((char)c);
        }
        throw protocol();
    }

    /** No timer while a negotiated watch is quiet. A partial message may take at most five seconds. */
    String read() throws IOException {
        int size = 0;
        boolean fragmented = false;
        ScheduledFuture<?> deadline = null;
        try {
            for (int frames = 0; frames < 256; frames++) {
                int flags = next();
                if (deadline == null) { firstByteNanos = System.nanoTime(); deadline = expireAfter(5_000); }
                int marker = next();
                int op = flags & 15;
                boolean fin = (flags & 128) != 0;
                if ((flags & 112) != 0 || (marker & 128) != 0) throw protocol();
                if (op >= 8) {
                    if (!fin || marker > 125 || op > 10) throw protocol();
                    if (op != 8 && controlLimit > 0) countControl();
                    fill(control, 0, marker);
                    if (op == 8) {
                        if (marker == 1) throw protocol();
                        if (marker >= 2) {
                            int code = (control[0] & 255) * 256 + (control[1] & 255);
                            if (!(code >= 1000 && code <= 1014 && code != 1004 && code != 1005 && code != 1006
                                    || code >= 3000 && code <= 4999)) throw protocol();
                            utf8(control, 2, marker - 2);
                        }
                        send(8, control, marker);
                        return null;
                    }
                    if (op == 9) send(10, control, marker);
                    if (!fragmented) { deadline.cancel(false); deadline = null; frames = -1; }
                    continue;
                }
                if (op != (fragmented ? 0 : 1)) throw protocol();
                int length = marker;
                if (length == 126) {
                    length = next() * 256 + next();
                    if (length < 126) throw protocol();
                } else if (length == 127) {
                    if ((next() | next() | next() | next() | next()) != 0) throw protocol();
                    length = next() * 65536 + next() * 256 + next();
                    if (length < 65536) throw protocol();
                }
                if (length > MAX_INPUT - size) throw protocol();
                fill(message, size, length);
                size += length;
                if (fin) return utf8(message, 0, size);
                fragmented = true;
            }
            throw protocol();
        } catch (ProtocolException bad) {
            try { send(8, new byte[]{3, (byte)234}, 2); } catch (IOException ignored) { }
            throw bad;
        } finally { if (deadline != null) deadline.cancel(false); }
    }

    // A player client needs no ping. So a few are fine and a flood is not.
    private void countControl() throws IOException {
        long now = nanos.getAsLong();
        if (controls == 0 || now - controlsSince >= TimeUnit.SECONDS.toNanos(60)) { controls = 0; controlsSince = now; }
        if (++controls > controlLimit) throw protocol();
    }

    void sendText(String text) throws IOException {
        byte[] bytes = text.getBytes(StandardCharsets.UTF_8);
        if (bytes.length > 8192) throw protocol();
        ScheduledFuture<?> deadline = expireAfter(5_000);
        try { send(1, bytes, bytes.length); } finally { deadline.cancel(false); }
    }

    private void requireLive() throws IOException {
        if (closed) throw new IOException("Socket cancelled");
        if (binding != null) binding.requireValid();
    }

    private synchronized void send(int op, byte[] bytes, int count) throws IOException {
        requireLive();
        if (op >= 8) {
            if (saidGoodbye) return; // No control frame may follow it.
            saidGoodbye = op == 8;
        }
        int header = count < 126 ? 2 : 4;
        byte[] frame = new byte[header + 4 + count];
        frame[0] = (byte)(128 | op);
        frame[1] = (byte)(128 | (count < 126 ? count : 126));
        if (header == 4) { frame[2] = (byte)(count >>> 8); frame[3] = (byte)count; }
        int mask = RANDOM.nextInt();
        for (int i = 0; i < 4; i++) frame[header + i] = (byte)(mask >>> (i * 8));
        for (int i = 0; i < count; i++) frame[header + 4 + i] = (byte)(bytes[i] ^ frame[header + (i & 3)]);
        requireLive();
        output.write(frame);
        requireLive();
        output.flush();
    }

    private int next() throws IOException {
        int b = input.read();
        if (b < 0) throw new EOFException("WebSocket closed");
        return b;
    }

    private void fill(byte[] data, int offset, int length) throws IOException {
        for (int n; length > 0; length -= n, offset += n) {
            n = input.read(data, offset, length);
            if (n < 0) throw new EOFException("WebSocket closed");
        }
    }

    private static String utf8(byte[] data, int offset, int length) throws IOException {
        try { return StandardCharsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(data, offset, length)).toString(); }
        catch (CharacterCodingException bad) { throw protocol(); }
    }

    long firstByteMs(long started, long now) {
        return Math.max(started, now - TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - firstByteNanos));
    }

    ScheduledFuture<?> expireAfter(long millis) { return TIMERS.schedule(this::close, millis, TimeUnit.MILLISECONDS); }
    private static ProtocolException protocol() { return new ProtocolException("Invalid direct WebSocket"); }
    @Override public void close() {
        closed = true;
        var held = transport;
        // Whoever comes second waits, so that the network is free for the next socket afterwards.
        if (held != null) { synchronized (held) { held.close(); } return; }
        Socket socket = raw;
        if (socket != null) try { socket.close(); } catch (IOException ignored) { }
    }
}
