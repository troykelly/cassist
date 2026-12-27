package app.cassist.android;

import java.io.IOException;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Function;
import java.util.stream.Collectors;

/**
 * Which of the phone's networks leads to the music player. Plain values only, so that it runs on the JVM.
 * A wrong choice is not a security problem: the pin is checked before anything is sent.
 */
final class NetworkChoice {
    enum Transport { WIFI, ETHERNET, OTHER }

    /** @param direct without a gateway; @param usable false for a route that rejects or drops */
    record Route(InetAddress destination, int prefix, boolean direct, boolean usable) {
        @Override public String toString() { return "Route"; }
    }

    /** @param blocked Android does not let this app use the network now */
    record Known<N>(N network, Transport transport, boolean vpn, boolean blocked,
                    List<InetAddress> own, List<Route> routes) {
        Known { own = List.copyOf(own); routes = List.copyOf(routes); }
        @Override public String toString() { return "Known"; }
    }

    /** @param sources the phone's own addresses, one of which a connection made now would use */
    record Choice<N>(N network, InetAddress target, List<InetAddress> sources) {
        @Override public String toString() { return "Choice"; }
    }

    /** Asks one network for all addresses of a name. */
    interface Lookup { InetAddress[] all(String host) throws IOException; }

    private NetworkChoice() {}

    /** The addresses that the player may have. A lookup that fails in any way gives none. */
    static List<InetAddress> addresses(LocalOrigin origin, Lookup lookup) {
        var accepted = new ArrayList<InetAddress>();
        try {
            // A numeric address comes back as it is, without a query.
            for (var address : lookup.all(origin.host().replaceAll("[\\[\\]]", ""))) { // [IPv6]
                try { origin.requireAddress(address); accepted.add(address); }
                catch (IllegalArgumentException notLocal) { /* Not an address of a home network. */ }
            }
        } catch (IOException | RuntimeException unknown) { /* This network does not know the name, or may not be asked. */ }
        return accepted;
    }

    /**
     * Keeps {@code current} (the same object) while it fits. Otherwise takes the network with the most specific
     * route, Ethernet before Wi-Fi, or null. {@code targets} is asked only about networks that may be used;
     * of several addresses, the first with a route counts.
     */
    static <N> Choice<N> pick(List<Known<N>> known, Function<N, List<InetAddress>> targets, Choice<N> current) {
        if (current != null && fits(known, current)) return current;
        Choice<N> best = null;
        int bestRank = -1;
        for (var candidate : known) {
            if (!eligible(candidate)) continue;
            for (var target : targets.apply(candidate.network())) {
                int prefix = route(known, candidate, target);
                if (prefix < 0) continue;
                int rank = 2 * prefix + (candidate.transport() == Transport.ETHERNET ? 1 : 0);
                if (rank > bestRank) {
                    best = new Choice<>(candidate.network(), target, sources(candidate, target));
                    bestRank = rank;
                }
                break;
            }
        }
        return best;
    }

    /**
     * Whether a connection made with this choice can still be alive. New addresses and routes do not matter,
     * nor does the end of one of several addresses: IPv6 replaces its temporary ones all the time.
     */
    static <N> boolean fits(List<Known<N>> known, Choice<N> choice) {
        for (var candidate : known)
            if (candidate.network().equals(choice.network()))
                return eligible(candidate) && route(known, candidate, choice.target()) >= 0 &&
                        sources(candidate, choice.target()).stream().anyMatch(choice.sources()::contains);
        return false;
    }

    private static boolean eligible(Known<?> network) {
        return network.transport() != Transport.OTHER && !network.vpn() && !network.blocked();
    }

    /** The length of the most specific route to the target, or -1. */
    private static <N> int route(List<Known<N>> known, Known<N> network, InetAddress target) {
        // The phone keeps traffic to any of its own addresses to itself, on whatever network it is sent.
        if (target.isLoopbackAddress() || known.stream().anyMatch(any -> any.own().contains(target)) ||
                sources(network, target).isEmpty()) return -1;
        int best = -1;
        boolean usable = false;
        for (var route : network.routes()) {
            if (!contains(route, target) || route.prefix() < best) continue;
            // No router forwards a link-local address.
            boolean leads = route.usable() && (!target.isLinkLocalAddress() || route.direct() && route.prefix() > 0);
            usable = leads || usable && route.prefix() == best;
            best = route.prefix();
        }
        return usable ? best : -1;
    }

    private static List<InetAddress> sources(Known<?> network, InetAddress target) {
        return network.own().stream().filter(own -> own.getClass() == target.getClass() &&
                (own instanceof Inet4Address || own.isLinkLocalAddress() == target.isLinkLocalAddress()))
                .collect(Collectors.toList());
    }

    private static boolean contains(Route route, InetAddress target) {
        byte[] net = route.destination().getAddress(), address = target.getAddress();
        if (net.length != address.length || route.prefix() < 0 || route.prefix() > 8 * net.length) return false;
        for (int bit = 0; bit < route.prefix(); bit++)
            if (((net[bit / 8] ^ address[bit / 8]) & 128 >> bit % 8) != 0) return false;
        return true;
    }
}
