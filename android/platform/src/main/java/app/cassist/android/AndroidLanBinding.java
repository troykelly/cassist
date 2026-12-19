package app.cassist.android;

import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.RouteInfo;
import android.os.Handler;
import android.os.Looper;

import java.io.IOException;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.Socket;
import java.util.Objects;
import java.util.function.Consumer;
import javax.net.SocketFactory;

/** Passive observation of one explicitly selected Android LAN network, without discovery. */
final class AndroidLanBinding implements AutoCloseable {
    static final class Ticket { private Ticket() {} }
    record Ready(Ticket ticket, ForegroundLibrary.Selection selection) {}

    private record Egress(String iface, Inet4Address source, int prefix, int transport) {}

    private final ConnectivityManager connectivity;
    private final Handler handler;
    private final ForegroundLibrary owner;
    private Consumer<Ready> observer;
    private Observation observation;
    private boolean closed, notifying;

    AndroidLanBinding(ConnectivityManager connectivity, Handler handler, ForegroundLibrary owner,
                      Consumer<Ready> observer) {
        this.connectivity = Objects.requireNonNull(connectivity);
        this.handler = Objects.requireNonNull(handler);
        this.owner = Objects.requireNonNull(owner);
        this.observer = Objects.requireNonNull(observer);
    }

    private final class Observation extends ConnectivityManager.NetworkCallback {
        final Ticket ticket = new Ticket();
        final Network network;
        final Inet4Address address;
        boolean registered, retired, unregistering;
        boolean available, unblocked;
        int transport = -1;
        Egress link;
        Egress admitted;
        DirectLocalSession.Binding binding;
        ForegroundLibrary.Selection selection;

        Observation(Network network, Inet4Address address) {
            this.network = network;
            this.address = address;
        }

        private boolean matches(Network incoming) {
            return onLane() && network.equals(incoming) && current(this);
        }

        @Override public void onAvailable(Network incoming) {
            if (!matches(incoming)) return;
            available = true;
            advance(this);
        }

        @Override public void onCapabilitiesChanged(Network incoming, NetworkCapabilities capabilities) {
            if (!matches(incoming)) return;
            transport = lanTransport(capabilities);
            if (transport == -1) retire(this, true);
            else advance(this);
        }

        @Override public void onLinkPropertiesChanged(Network incoming, LinkProperties properties) {
            if (!matches(incoming)) return;
            link = route(properties, address);
            if (link == null) retire(this, true);
            else advance(this);
        }

        @Override public void onBlockedStatusChanged(Network incoming, boolean blocked) {
            if (!matches(incoming)) return;
            if (blocked) retire(this, true);
            else { unblocked = true; advance(this); }
        }

        @Override public void onLost(Network incoming) {
            if (matches(incoming)) retire(this, true);
        }

        @Override public void onUnavailable() {
            if (onLane() && current(this)) retire(this, true);
        }
    }

    private boolean onLane() { return Looper.myLooper() == handler.getLooper(); }

    private synchronized boolean current(Observation candidate) {
        return !closed && observation == candidate && !candidate.retired;
    }

    /** Inert until all passive snapshots for this ticket qualify. Never pairs or connects. */
    Ticket select(Network network, InetAddress address) {
        if (!onLane() || network == null || !(address instanceof Inet4Address peer) || !privateAddress(peer)) return null;
        final Observation old;
        synchronized (this) {
            if (closed || notifying) return null;
            old = observation;
        }
        if (old != null) retire(old, true);
        var next = new Observation(network, peer);
        synchronized (this) {
            if (closed || observation != null) return null;
            observation = next; // Reserve the slot through registration and any late unregister.
        }
        try {
            var request = new NetworkRequest.Builder().clearCapabilities()
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_TRUSTED)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_RESTRICTED)
                    .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                    .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET).build();
            connectivity.registerNetworkCallback(request, next, handler);
        } catch (RuntimeException refused) {
            synchronized (this) { if (observation == next) observation = null; }
            return null;
        }
        synchronized (this) { next.registered = true; }
        if (!current(next)) { unregister(next); return null; }
        return next.ticket;
    }

    boolean cancel(Ticket ticket) {
        if (!onLane() || ticket == null) return false;
        final Observation old;
        synchronized (this) {
            old = observation;
            if (notifying || old == null || old.ticket != ticket || old.retired) return false;
        }
        return retire(old, true);
    }

    private void advance(Observation entry) {
        if (!entry.available || !entry.unblocked || entry.transport == -1 || entry.link == null) return;
        var snapshot = new Egress(entry.link.iface(), entry.link.source(), entry.link.prefix(), entry.transport);
        final DirectLocalSession.Binding binding;
        boolean changed;
        synchronized (this) {
            if (!current(entry) || !entry.registered) return;
            changed = entry.admitted != null && !entry.admitted.equals(snapshot);
            if (entry.admitted != null) binding = null;
            else {
                entry.admitted = snapshot;
                binding = DirectLocalSession.Binding.revocable(new BoundFactory(entry.network), entry.address);
                entry.binding = binding; // Emergency dispose can invalidate during owner.choose.
                notifying = true;
            }
        }
        if (changed) { retire(entry, true); return; }
        if (binding == null) return;

        ForegroundLibrary.Selection selection = null;
        try {
            selection = owner.choose(binding);
            final Consumer<Ready> listener;
            synchronized (this) {
                if (selection != null && current(entry) && binding.valid()) {
                    entry.selection = selection;
                    listener = observer;
                } else listener = null;
            }
            if (listener == null) {
                retire(entry, true);
                if (selection != null) owner.lost(selection);
            } else listener.accept(new Ready(entry.ticket, selection));
        } catch (RuntimeException refused) {
            retire(entry, true);
        } finally {
            synchronized (this) { notifying = false; }
        }
    }

    private boolean retire(Observation entry, boolean reportLoss) {
        final DirectLocalSession.Binding binding;
        final ForegroundLibrary.Selection selection;
        final boolean first;
        synchronized (this) {
            if (observation != entry) return false;
            first = !entry.retired;
            entry.retired = true;
            binding = entry.binding;
            selection = entry.selection;
            entry.selection = null;
        }
        try {
            if (binding != null) binding.invalidate();
            if (first && reportLoss && selection != null) owner.lost(selection);
        } finally { unregister(entry); }
        return first;
    }

    private void unregister(Observation entry) {
        synchronized (this) {
            if (!entry.registered || entry.unregistering) return;
            entry.unregistering = true;
        }
        boolean removed = false;
        try {
            connectivity.unregisterNetworkCallback(entry);
            removed = true;
        } catch (RuntimeException refused) {
            // Registration may remain installed: fail closed, never accumulate callbacks.
        } finally {
            synchronized (this) {
                entry.binding = null;
                if (observation == entry) observation = null;
                if (!removed) { closed = true; observer = null; }
            }
        }
    }

    @Override public void close() { stop(onLane()); }

    /** Independent of Handler progress. No foreground callback is invoked here. */
    void dispose() { stop(false); }

    private void stop(boolean reportLoss) {
        final Observation old;
        synchronized (this) {
            closed = true;
            observer = null;
            old = observation;
        }
        if (old != null) retire(old, reportLoss);
    }

    private static int lanTransport(NetworkCapabilities caps) {
        if (!caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN) ||
                !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_TRUSTED) ||
                !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_RESTRICTED)) return -1;
        boolean wifi = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI);
        boolean ethernet = caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET);
        // Only the named API 36 public transports can be checked here. In
        // particular, NetworkCapabilities has no public transport enumerator.
        if (wifi == ethernet || caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_BLUETOOTH) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI_AWARE) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_LOWPAN) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_USB) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_THREAD) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_SATELLITE)) return -1;
        return wifi ? NetworkCapabilities.TRANSPORT_WIFI : NetworkCapabilities.TRANSPORT_ETHERNET;
    }

    private static Egress route(LinkProperties link, Inet4Address peer) {
        String iface = link.getInterfaceName();
        if (iface == null || iface.isBlank() || link.getNat64Prefix() != null) return null;
        var addresses = link.getLinkAddresses();
        var routes = link.getRoutes();
        if (addresses.size() > 64 || routes.size() > 128) return null;
        Inet4Address source = null;
        int prefix = 0;
        for (LinkAddress candidate : addresses) {
            if (!(candidate.getAddress() instanceof Inet4Address local)) continue;
            if (source != null || peer.equals(local) || !privateAddress(local)) return null;
            source = local;
            prefix = candidate.getPrefixLength();
        }
        if (source == null || prefix < 1 || prefix > 30) return null;
        int mask = -1 << (32 - prefix);
        int local = ipv4(source), target = ipv4(peer), subnet = local & mask;
        if ((target & mask) != subnet || target == subnet || target == (subnet | ~mask) ||
                local == subnet || local == (subnet | ~mask)) return null;

        RouteInfo best = null;
        int specificity = -1;
        boolean tied = false;
        for (RouteInfo entry : routes) {
            var destination = entry.getDestination();
            if (!(destination.getAddress() instanceof Inet4Address) || !entry.matches(peer)) continue;
            int length = destination.getPrefixLength();
            if (length > specificity) { best = entry; specificity = length; tied = false; }
            else if (length == specificity) tied = true;
        }
        // Require the connected route for the sole primary IPv4 address, not a
        // host override, off-link gateway, conflicting egress or default route.
        if (best == null || tied || specificity != prefix || best.isDefaultRoute() || best.hasGateway() ||
                best.getType() != RouteInfo.RTN_UNICAST || !iface.equals(best.getInterface())) return null;
        return new Egress(iface, source, prefix, -1);
    }

    private static int ipv4(Inet4Address address) {
        byte[] bytes = address.getAddress();
        return (bytes[0] & 255) << 24 | (bytes[1] & 255) << 16 | (bytes[2] & 255) << 8 | (bytes[3] & 255);
    }

    private static boolean privateAddress(Inet4Address address) {
        int ip = ipv4(address);
        return (ip >>> 24) == 10 || (ip >>> 20) == 0xac1 || (ip >>> 16) == 0xc0a8;
    }

    private static final class BoundFactory extends SocketFactory {
        private final Network network;
        BoundFactory(Network network) { this.network = network; }
        @Override public Socket createSocket() throws IOException { return network.getSocketFactory().createSocket(); }
        @Override public Socket createSocket(String host, int port) throws IOException { throw refused(); }
        @Override public Socket createSocket(String host, int port, InetAddress local, int localPort) throws IOException { throw refused(); }
        @Override public Socket createSocket(InetAddress host, int port) throws IOException { throw refused(); }
        @Override public Socket createSocket(InetAddress host, int port, InetAddress local, int localPort) throws IOException { throw refused(); }
        private static IOException refused() { return new IOException("Only an unconnected selected-network socket is permitted"); }
    }
}
