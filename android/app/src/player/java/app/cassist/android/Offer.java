package app.cassist.android;

import java.net.Inet4Address;
import java.net.Inet6Address;
import java.net.InetAddress;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Collection;
import java.util.Comparator;
import java.util.Map;

/**
 * A Cassist that says it is in this network. <b>Found, not trusted:</b> anybody at home can announce anything.
 * Nothing is sent to it. Only a code whose key is {@link #id} proves which one it is.
 *
 * @param service the name in the network, which is unique there
 * @param name    the same, to show
 */
record Offer(String service, String name, String id, LocalOrigin origin) {
    private static final int NAME_LIMIT = 63; // Of a service name (RFC 6763, 4.1.1).

    /** Null if it is none that this app can use. The order of the addresses means nothing. */
    static Offer of(String service, Collection<InetAddress> addresses, int port, Map<String, byte[]> text) {
        String id = value(text, "id");
        if (service == null || port < 1 || port > 65535 || !"1".equals(value(text, "txtvers"))
                || id == null || !id.matches(PairingClient.SECRET)
                || !Arrays.asList(String.valueOf(value(text, "protovers")).split(",")).contains("1")) return null;
        return addresses.stream().filter(Offer::home)
                // IPv4 first. Then always the same one, so that the number on the screen does not jump.
                .min(Comparator.<InetAddress>comparingInt(one -> one.getAddress().length).thenComparing(InetAddress::getAddress, Arrays::compareUnsigned))
                .map(address -> new Offer(service, shown(service), id, origin(address, port))).orElse(null);
    }

    /** What stands below the name. */
    String number() { return origin.host(); }

    /** Two Cassists cannot have one name in one network, so the second one gets a number: "Cassist (2)". */
    boolean sameName(Offer other) { return plain(name).equalsIgnoreCase(plain(other.name)); }

    private static String plain(String name) { return name.replaceFirst(" ?\\([0-9]{1,3}\\)$", ""); }

    /** Private addresses only. Loopback, link-local, public and carrier addresses are nothing to go to from here. */
    private static boolean home(InetAddress address) {
        byte[] ip = address.getAddress();
        if (address instanceof Inet4Address) return address.isSiteLocalAddress();
        return address instanceof Inet6Address && (ip[0] & 254) == 252;
    }

    private static LocalOrigin origin(InetAddress address, int port) {
        String host = address instanceof Inet4Address ? address.getHostAddress() : "[" + LocalOrigin.ipv6(address.getAddress()) + "]";
        return LocalOrigin.parse(URI.create("https://" + host + (port == 443 ? "" : ":" + port)));
    }

    /** Keys have no capitals of their own (RFC 6763, 6.4). */
    private static String value(Map<String, byte[]> text, String key) {
        for (var entry : text.entrySet())
            if (key.equalsIgnoreCase(entry.getKey())) return entry.getValue() == null ? null : new String(entry.getValue(), StandardCharsets.UTF_8);
        return null;
    }

    /** A name from outside: no control or direction characters, not endless, never empty. */
    private static String shown(String name) {
        var result = new StringBuilder();
        name.codePoints().filter(c -> switch (Character.getType(c)) {
            case Character.CONTROL, Character.FORMAT, Character.SURROGATE, Character.PRIVATE_USE, Character.UNASSIGNED,
                 Character.LINE_SEPARATOR, Character.PARAGRAPH_SEPARATOR -> false;
            default -> true;
        }).limit(NAME_LIMIT).forEach(result::appendCodePoint);
        String text = result.toString().strip();
        return text.isEmpty() ? "Cassist" : text;
    }
}
