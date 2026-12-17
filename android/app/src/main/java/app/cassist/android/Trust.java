package app.cassist.android;

import java.net.InetAddress;
import java.net.URI;
import java.net.UnknownHostException;
import java.security.MessageDigest;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import java.util.ArrayList;
import java.util.Base64;
import java.util.List;
import javax.net.ssl.X509TrustManager;

final class Trust {
    static final class Origin {
        final String text;
        final String host;

        private Origin(String text, String host) { this.text = text; this.host = host; }

        static Origin parse(String input) {
            if (input.length() > 300 || !input.startsWith("https://")) throw invalid();
            URI uri = URI.create(input);
            String host = uri.getHost();
            int port = uri.getPort();
            if (host == null || port < -1 || port == 0 || port == 443 || port > 65535) throw invalid();
            String bare = host;
            if (host.startsWith("[")) {
                bare = host.substring(1, host.length() - 1);
                if (!bare.matches("[0-9a-f:]+")) throw invalid();
                try {
                    byte[] ip = InetAddress.getByName(bare).getAddress();
                    if (ip.length != 16 || !bare.equals(ipv6(ip))) throw invalid();
                } catch (UnknownHostException ex) { throw invalid(); }
            } else {
                if (host.length() > 253) throw invalid();
                String[] labels = host.split("\\.", -1);
                if (host.matches("[0-9.]+")) {
                    if (labels.length != 4) throw invalid();
                    for (String part : labels) {
                        if (!part.matches("0|[1-9][0-9]{0,2}") || Integer.parseInt(part) > 255) throw invalid();
                    }
                } else {
                    if (labels[labels.length - 1].matches("[0-9]+|0x[0-9a-f]*")) throw invalid();
                    for (String label : labels) {
                        if (!label.matches("[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?")) throw invalid();
                        if (label.startsWith("xn--")) {
                            // The Android ICU implementation follows UTS #46 non-transitional processing.
                            android.icu.text.IDNA idna = android.icu.text.IDNA.getUTS46Instance(
                                    android.icu.text.IDNA.USE_STD3_RULES | android.icu.text.IDNA.CHECK_BIDI
                                    | android.icu.text.IDNA.CHECK_CONTEXTJ | android.icu.text.IDNA.CHECK_CONTEXTO
                                    | android.icu.text.IDNA.NONTRANSITIONAL_TO_ASCII);
                            android.icu.text.IDNA.Info info = new android.icu.text.IDNA.Info();
                            String canonical = idna.labelToASCII(label, new StringBuilder(), info).toString();
                            if (info.hasErrors() || !label.equals(canonical)) throw invalid();
                        }
                    }
                }
            }
            String canonical = "https://" + host + (port == -1 ? "" : ":" + port);
            if (!input.equals(canonical)) throw invalid();
            return new Origin(canonical, bare);
        }
    }

    static String ipv6(byte[] ip) {
        int[] words = new int[8];
        int best = -1, length = 1;
        for (int i = 0, start = 0; i < 8; i++) {
            words[i] = ((ip[i * 2] & 255) << 8) | (ip[i * 2 + 1] & 255);
            if (words[i] != 0) start = i + 1;
            else if (i - start + 1 > length) { best = start; length = i - start + 1; }
        }
        StringBuilder result = new StringBuilder();
        for (int i = 0; i < 8; i++) {
            if (i == best) { result.append("::"); i += length - 1; continue; }
            if (result.length() > 0 && result.charAt(result.length() - 1) != ':') result.append(':');
            result.append(Integer.toHexString(words[i]));
        }
        return result.toString();
    }

    static boolean local(InetAddress address) {
        byte[] bytes = address.getAddress();
        int a = bytes[0] & 255, b = bytes[1] & 255;
        if (bytes.length == 4) return a == 10 || (a == 172 && b >= 16 && b <= 31)
                || (a == 192 && b == 168) || (a == 169 && b == 254);
        // Local unicast only; link-local IPv6 needs an interface zone which v1 does not permit.
        return (a & 254) == 252;
    }

    static List<InetAddress> localOnly(InetAddress[] resolved) throws UnknownHostException {
        List<InetAddress> result = new ArrayList<>();
        for (InetAddress address : resolved) if (local(address)) result.add(address);
        if (result.isEmpty()) throw new UnknownHostException("No local address");
        return result;
    }

    static byte[] secret(String text) {
        if (!text.matches("[A-Za-z0-9_-]{43}")) throw invalid();
        byte[] bytes = Base64.getUrlDecoder().decode(text);
        if (bytes.length != 32 || !encoded(bytes).equals(text)) throw invalid();
        return bytes;
    }

    static String encoded(byte[] bytes) { return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes); }
    private static IllegalArgumentException invalid() { return new IllegalArgumentException("Invalid pairing details"); }

    static final class Envelope {
        final Origin origin;
        final String pin;
        final String grant;

        private Envelope(Origin origin, String pin, String grant) {
            this.origin = origin; this.pin = pin; this.grant = grant;
        }

        static Envelope parse(String input) {
            if (input.length() > 1024 || input.getBytes(java.nio.charset.StandardCharsets.UTF_8).length > 1024) throw invalid();
            // Parse the closed envelope strictly, including duplicate-key rejection.
            android.util.JsonReader reader = new android.util.JsonReader(new java.io.StringReader(input));
            try (reader) {
                String origin = null, pin = null, grant = null;
                boolean version = false;
                reader.beginObject();
                while (reader.hasNext()) {
                    switch (reader.nextName()) {
                        case "version":
                            if (version || reader.peek() != android.util.JsonToken.NUMBER || !"1".equals(reader.nextString())) throw invalid();
                            version = true;
                            break;
                        case "origin": if (origin != null) throw invalid(); origin = string(reader); break;
                        case "spkiSha256": if (pin != null) throw invalid(); pin = string(reader); break;
                        case "grant": if (grant != null) throw invalid(); grant = string(reader); break;
                        default: throw invalid();
                    }
                }
                reader.endObject();
                if (reader.peek() != android.util.JsonToken.END_DOCUMENT || !version || origin == null || pin == null || grant == null) throw invalid();
                secret(pin); secret(grant);
                return new Envelope(Origin.parse(origin), pin, grant);
            } catch (java.io.IOException | IllegalStateException ex) { throw invalid(); }
        }

        private static String string(android.util.JsonReader reader) throws java.io.IOException {
            if (reader.peek() != android.util.JsonToken.STRING) throw invalid();
            return reader.nextString();
        }
    }

    static final class PinnedLeaf implements X509TrustManager {
        private final byte[] pin;
        PinnedLeaf(String pin) { this.pin = secret(pin); }
        @Override public X509Certificate[] getAcceptedIssuers() { return new X509Certificate[0]; }
        @Override public void checkClientTrusted(X509Certificate[] chain, String auth) throws CertificateException {
            throw new CertificateException("Client authentication not supported");
        }
        @Override public void checkServerTrusted(X509Certificate[] chain, String auth) throws CertificateException {
            if (chain == null || chain.length == 0 || chain[0] == null) throw new CertificateException("Missing peer certificate");
            X509Certificate leaf = chain[0];
            leaf.checkValidity();
            try {
                byte[] actual = MessageDigest.getInstance("SHA-256").digest(leaf.getPublicKey().getEncoded());
                if (!MessageDigest.isEqual(pin, actual)) throw new CertificateException("Engine fingerprint mismatch");
            } catch (java.security.NoSuchAlgorithmException ex) { throw new CertificateException(ex); }
        }
    }
}
