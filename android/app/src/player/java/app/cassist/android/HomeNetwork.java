package app.cassist.android;

import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.RouteInfo;
import android.os.Build;
import android.os.Handler;

import java.io.IOException;
import java.net.InetAddress;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.function.Consumer;
import java.util.stream.Collectors;

/**
 * Follows the Wi-Fi or Ethernet network through which the paired music player is reachable. Never mobile data,
 * a VPN or the default network. Use it only on the Handler's thread; the listener is called there too.
 */
final class HomeNetwork implements PairingFlow.Networks {
    private final ConnectivityManager connectivity;
    private final Handler handler;
    private Watch watch;

    HomeNetwork(ConnectivityManager connectivity, Handler handler) {
        this.connectivity = Objects.requireNonNull(connectivity);
        this.handler = Objects.requireNonNull(handler);
    }

    /**
     * Starts with no network; the listener hears each change: a binding, or null for none. A binding is already
     * invalid when its loss is reported. To look for the player afresh (it may have a new address), start again.
     */
    @Override public void start(LocalOrigin origin, Consumer<DirectLocalSession.Binding> listener) {
        stop();
        var next = new Watch(origin, listener);
        // The transports are alternatives. A VPN is never chosen, but its start and end change what is permitted.
        var request = new NetworkRequest.Builder().clearCapabilities()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
                .addTransportType(NetworkCapabilities.TRANSPORT_VPN).build();
        connectivity.registerNetworkCallback(request, next, handler);
        watch = next;
    }

    /** Ends the current binding. The listener is not called again. */
    @Override public void stop() {
        checkThread();
        var old = watch;
        if (old == null) return;
        watch = null;
        if (old.binding != null) old.binding.invalidate();
        connectivity.unregisterNetworkCallback(old);
    }

    private void checkThread() {
        if (!handler.getLooper().isCurrentThread()) throw new IllegalStateException("Wrong thread");
    }

    /** What Android has said about one network so far. */
    private static final class Seen {
        NetworkCapabilities capabilities;
        LinkProperties link;
        Boolean blocked;
    }

    private final class Watch extends ConnectivityManager.NetworkCallback {
        private final LocalOrigin origin;
        private final Consumer<DirectLocalSession.Binding> listener;
        private final Map<Network, Seen> seen = new LinkedHashMap<>();
        private List<NetworkChoice.Known<Network>> known = List.of();
        private NetworkChoice.Choice<Network> choice;
        private DirectLocalSession.Binding binding;
        private int search;

        Watch(LocalOrigin origin, Consumer<DirectLocalSession.Binding> listener) {
            this.origin = Objects.requireNonNull(origin);
            this.listener = Objects.requireNonNull(listener);
        }

        @Override public void onCapabilitiesChanged(Network network, NetworkCapabilities capabilities) {
            seen(network).capabilities = capabilities;
            update(false);
        }

        @Override public void onLinkPropertiesChanged(Network network, LinkProperties link) {
            seen(network).link = link;
            update(true); // It may bring the name server that a search without a result lacked.
        }

        @Override public void onBlockedStatusChanged(Network network, boolean blocked) {
            seen(network).blocked = blocked;
            update(false);
        }

        @Override public void onLost(Network network) {
            seen.remove(network);
            update(false);
        }

        private Seen seen(Network network) { return seen.computeIfAbsent(network, any -> new Seen()); }

        private boolean stopped() { return watch != this; }

        private void update(boolean again) {
            if (stopped()) return;
            var before = known;
            known = known(seen);
            if (choice != null && !NetworkChoice.fits(known, choice)) {
                report(null);
                if (!stopped()) search();
            } else if (choice == null) {
                if (again || !known.equals(before)) search();
            } else if (!vpns(known).equals(vpns(before))) search();
        }

        /** Names are looked up and permission is tried off the Handler's thread: both can wait for the system. */
        private void search() {
            int number = ++search;
            var networks = known;
            if (networks.isEmpty()) return;
            var current = choice;
            var thread = new Thread(() -> {
                var kept = current != null && permitted(current.network()) ? current : null;
                var found = NetworkChoice.pick(networks, this::addresses, kept);
                handler.post(() -> { if (!stopped() && number == search) found(found); });
            }, "home-network");
            thread.setDaemon(true);
            thread.start();
        }

        private void found(NetworkChoice.Choice<Network> found) {
            if (found == choice) return;
            if (choice != null) report(null);
            if (stopped() || found == null) return;
            if (NetworkChoice.fits(known, found)) report(found);
            else search(); // Something changed during the search.
        }

        private void report(NetworkChoice.Choice<Network> next) {
            if (binding != null) binding.invalidate();
            choice = next;
            binding = next == null ? null :
                    DirectLocalSession.Binding.revocable(next.network().getSocketFactory(), next.target());
            listener.accept(binding);
        }

        private List<InetAddress> addresses(Network network) {
            var accepted = new ArrayList<InetAddress>();
            if (!permitted(network)) return accepted;
            try {
                // A numeric address comes back as it is, without a query.
                for (var address : network.getAllByName(origin.host().replaceAll("[\\[\\]]", ""))) { // [IPv6]
                    try { origin.requireAddress(address); accepted.add(address); }
                    catch (IllegalArgumentException notLocal) { /* Not an address of a home network. */ }
                }
            } catch (IOException unknown) { /* This network does not know the name. */ }
            return accepted;
        }
    }

    /** A VPN app can forbid other networks. Only an attempt shows it; nothing is sent. */
    private static boolean permitted(Network network) {
        try (var socket = network.getSocketFactory().createSocket()) { return !socket.isClosed(); }
        catch (IOException refused) { return false; }
    }

    private static List<Network> vpns(List<NetworkChoice.Known<Network>> known) {
        return known.stream().filter(NetworkChoice.Known::vpn).map(NetworkChoice.Known::network)
                .collect(Collectors.toList());
    }

    private static List<NetworkChoice.Known<Network>> known(Map<Network, Seen> seen) {
        var known = new ArrayList<NetworkChoice.Known<Network>>();
        seen.forEach((network, facts) -> {
            if (facts.capabilities == null || facts.link == null || facts.blocked == null) return;
            var routes = new ArrayList<NetworkChoice.Route>();
            for (RouteInfo route : facts.link.getRoutes()) {
                var destination = route.getDestination();
                boolean usable = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                        route.getType() == RouteInfo.RTN_UNICAST;
                routes.add(new NetworkChoice.Route(destination.getAddress(), destination.getPrefixLength(),
                        !route.hasGateway(), usable));
            }
            known.add(new NetworkChoice.Known<>(network, transport(facts.capabilities),
                    facts.capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN), facts.blocked,
                    facts.link.getLinkAddresses().stream().map(LinkAddress::getAddress)
                            .collect(Collectors.toList()), routes));
        });
        return known;
    }

    private static NetworkChoice.Transport transport(NetworkCapabilities network) {
        boolean wifi = network.hasTransport(NetworkCapabilities.TRANSPORT_WIFI);
        // A mobile operator's own Wi-Fi can be both; it is not a home network.
        if (network.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) ||
                !network.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_RESTRICTED) ||
                !wifi && !network.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET))
            return NetworkChoice.Transport.OTHER;
        return wifi ? NetworkChoice.Transport.WIFI : NetworkChoice.Transport.ETHERNET;
    }
}
