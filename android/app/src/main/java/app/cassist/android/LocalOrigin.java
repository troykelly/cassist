package app.cassist.android;

import java.net.Inet6Address;
import java.net.InetAddress;
import java.net.URI;
import java.net.UnknownHostException;
import java.util.Arrays;

/** Canonical paired origin, independent of the selected socket address. Never resolves DNS names. */
final class LocalOrigin {
    private final URI uri;
    private final InetAddress literal;

    private LocalOrigin(URI uri, InetAddress literal) { this.uri = uri; this.literal = literal; }

    URI uri() { return uri; }
    String host() { return uri.getHost(); }
    /** Null if the host is a name. */
    InetAddress literal() { return literal; }
    String authority() { return uri.getRawAuthority(); }
    int port() { return uri.getPort() == -1 ? 443 : uri.getPort(); }

    /** Its text is canonical, so the same address is the same origin. */
    @Override public boolean equals(Object other) { return other instanceof LocalOrigin one && uri.toString().equals(one.uri.toString()); }
    @Override public int hashCode() { return uri.toString().hashCode(); }

    static LocalOrigin parse(URI uri) {
        if (uri == null) throw invalid();
        String text = uri.toString();
        String name = uri.getHost();
        int port = uri.getPort();
        if (text.length() > 267 || name == null || port == 0 || port == 443 || port > 65535 ||
                !text.equals("https://" + name + (port < 0 ? "" : ":" + port))) throw invalid();
        InetAddress literal = null;
        try {
            if (name.startsWith("[")) {
                // Bracketed, unscoped hexadecimal IPv6 only, never DNS or mapped IPv4.
                if (!name.matches("\\[[0-9a-f:]+\\]") || name.indexOf(':') < 0) throw invalid();
                literal = InetAddress.getByName(name);
                if (!(literal instanceof Inet6Address) || !name.equals("[" + ipv6(literal.getAddress()) + "]")) throw invalid();
            } else if (name.matches("[0-9.]+")) {
                String[] parts = name.split("\\.", -1);
                if (parts.length != 4) throw invalid();
                byte[] bytes = new byte[4];
                for (int i = 0; i < parts.length; i++) {
                    if (!parts[i].matches("0|[1-9][0-9]{0,2}") || Integer.parseInt(parts[i]) > 255) throw invalid();
                    bytes[i] = (byte) Integer.parseInt(parts[i]);
                }
                literal = InetAddress.getByAddress(bytes);
            } else {
                // Remain conservative until an IDNA2008 validator is supplied.
                String[] labels = name.split("\\.", -1);
                if (name.length() > 253 || labels[labels.length - 1].matches("[0-9]+|0x[0-9a-f]*")) throw invalid();
                for (String label : labels)
                    if (label.startsWith("xn--") || !label.matches("[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?")) throw invalid();
            }
        } catch (UnknownHostException invalidLiteral) { throw invalid(); }
        if (literal != null && !allows(literal, false)) throw invalid();
        return new LocalOrigin(uri, literal);
    }

    private static IllegalArgumentException invalid() { return new IllegalArgumentException("Invalid local origin or binding"); }

    static void requireLocal(InetAddress address) {
        if (!allows(address, true)) throw invalid();
    }

    void requireAddress(InetAddress address) {
        if (!allows(address, literal == null) || literal != null &&
                (!literal.getClass().equals(address.getClass()) || !Arrays.equals(literal.getAddress(), address.getAddress())))
            throw invalid();
    }

    private static boolean allows(InetAddress address, boolean dnsPossible) {
        if (address == null) return false;
        byte[] ip = address.getAddress();
        int a = ip[0] & 255, b = ip[1] & 255;
        if (ip.length == 4)
            return a == 127 || a == 10 || a == 172 && b >= 16 && b <= 31 || a == 192 && b == 168 || a == 169 && b == 254;
        if (!(address instanceof Inet6Address v6)) return false;
        boolean scoped = v6.getScopeId() != 0;
        if (v6.isLinkLocalAddress()) return scoped && dnsPossible;
        return !scoped && (v6.isLoopbackAddress() || (a & 254) == 252);
    }

    /** As RFC 5952 writes it. */
    static String ipv6(byte[] bytes) {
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
}
