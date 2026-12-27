package app.cassist.android;

import java.io.Closeable;
import java.io.DataInputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Base64;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import javax.net.SocketFactory;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLSocket;

/** A player with real TLS that answers pairing requests as the test says. All values are made up. */
final class PairingPlayer implements Closeable {
    static final String BUSY = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\n\r\n";
    static final String SAVING = "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nContent-Length: 0\r\n\r\n";
    static final String REFUSED = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
    /** Reads the request and says nothing. */
    static final String SILENT = "";
    static final String BEARER = secret('b');
    static final long EXPIRES = 2_000_000_000L;
    /** Only a fault takes this long. */
    static final int PATIENCE_MS = 20_000;

    /** One certificate, made once for each test class. */
    static final class Identity {
        final SSLContext context;
        final String pin;

        Identity(File folder) throws Exception { this(folder, "-1d"); }

        /** @param begins as keytool takes it; the certificate lasts 30 days, or 10 if it is an old one */
        Identity(File folder, String begins) throws Exception {
            String password = "synthetic-test";
            var file = new File(folder, "player.p12");
            var keytool = new ProcessBuilder(System.getProperty("java.home") + "/bin/keytool", "-genkeypair", "-alias", "synthetic",
                    "-dname", "CN=synthetic", "-ext", "SAN=ip:127.0.0.1", "-keyalg", "EC", "-groupname", "secp256r1",
                    "-startdate", begins, "-validity", begins.equals("-1d") ? "30" : "10", "-storetype", "PKCS12", "-keystore", file.getPath(),
                    "-storepass", password).redirectErrorStream(true).redirectOutput(new File(folder, "keytool.txt")).start();
            if (keytool.waitFor() != 0) throw new IOException("keytool failed");
            var keys = KeyStore.getInstance("PKCS12");
            try (InputStream input = new FileInputStream(file)) { keys.load(input, password.toCharArray()); }
            var manager = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
            manager.init(keys, password.toCharArray());
            context = SSLContext.getInstance("TLS");
            context.init(manager.getKeyManagers(), null, null);
            pin = Base64.getUrlEncoder().withoutPadding().encodeToString(MessageDigest.getInstance("SHA-256")
                    .digest(keys.getCertificate("synthetic").getPublicKey().getEncoded()));
        }
    }

    private final Identity identity;
    private final ServerSocket server = new ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"));
    /** The bodies of the requests, in their order. */
    final List<String> requests = Collections.synchronizedList(new ArrayList<>());
    /** Counted down when the first request is here. */
    final CountDownLatch asked = new CountDownLatch(1);

    PairingPlayer(Identity identity) throws IOException {
        this.identity = identity;
        server.setSoTimeout(PATIENCE_MS);
    }

    static String secret(char value) {
        byte[] bytes = new byte[32];
        Arrays.fill(bytes, (byte) value);
        return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    static String code(int port, String pin, char grant) {
        return Base64.getUrlEncoder().withoutPadding().encodeToString(("{\"version\":1,\"origin\":\"https://127.0.0.1:" + port
                + "\",\"spkiSha256\":\"" + pin + "\",\"grant\":\"" + secret(grant) + "\"}").getBytes(StandardCharsets.UTF_8));
    }

    static String receipt() { return receipt(EXPIRES); }

    static String receipt(long expires) {
        String body = "{\"controllerId\":\"c\",\"accessToken\":\"" + BEARER + "\",\"tokenType\":\"Bearer\",\"expiresAtUnixSeconds\":"
                + expires + ",\"permission\":\"control\"}";
        return "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: " + body.length() + "\r\n\r\n" + body;
    }

    static DirectLocalSession.Binding loopback() throws IOException {
        return DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
    }

    String address() { return "127.0.0.1:" + server.getLocalPort(); }
    String code(char grant) { return code(server.getLocalPort(), identity.pin, grant); }
    String codeWithAnotherPin(char grant) { return code(server.getLocalPort(), secret('x'), grant); }

    /**
     * One connection for each answer. Each one lasts until the app has ended it, so the app has
     * read the answer when the result is there.
     */
    CompletableFuture<Void> play(String... answers) {
        var result = new CompletableFuture<Void>();
        var thread = new Thread(() -> {
            try {
                for (String answer : answers) serve(answer);
                result.complete(null);
            } catch (IOException | RuntimeException failed) { result.completeExceptionally(failed); }
        }, "Scripted player");
        thread.setDaemon(true);
        thread.start();
        return result;
    }

    static void finished(CompletableFuture<Void> played) throws Exception { played.get(PATIENCE_MS, TimeUnit.MILLISECONDS); }

    private void serve(String answer) throws IOException {
        try (var raw = server.accept()) {
            raw.setSoTimeout(PATIENCE_MS);
            var tls = (SSLSocket) identity.context.getSocketFactory().createSocket(raw, null, server.getLocalPort(), true);
            tls.setUseClientMode(false);
            DataInputStream in;
            try {
                tls.startHandshake();
                in = new DataInputStream(tls.getInputStream());
                String request = request(in);
                if (request == null) return;
                requests.add(request);
            } catch (java.net.SocketTimeoutException silent) { throw silent;
            } catch (IOException ended) { return; } // The app does not trust this player, or was cancelled.
            asked.countDown();
            tls.getOutputStream().write(answer.getBytes(StandardCharsets.US_ASCII));
            tls.getOutputStream().flush();
            try { while (in.read() >= 0) { /* Until the app hangs up. */ } }
            catch (java.net.SocketTimeoutException silent) { throw silent; }
            catch (IOException reset) { /* Also an end. */ }
        }
    }

    /** The body, or null if the app hung up without a request. */
    private static String request(DataInputStream in) throws IOException {
        var head = new StringBuilder();
        while (head.indexOf("\r\n\r\n") < 0) {
            int next = in.read();
            if (next < 0) {
                if (head.length() > 0) throw new IllegalStateException("Half a request");
                return null;
            }
            head.append((char) next);
        }
        if (!head.toString().startsWith("POST /v1/pairing HTTP/1.1\r\n")) throw new IllegalStateException("Another request");
        byte[] body = new byte[Integer.parseInt(head.toString().split("Content-Length: ")[1].trim())];
        in.readFully(body);
        return new String(body, StandardCharsets.US_ASCII);
    }

    @Override public void close() throws IOException { server.close(); }
}
