package app.cassist.android;

import android.annotation.SuppressLint;
import android.content.Context;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Handler;
import android.os.ext.SdkExtensions;
import java.net.InetAddress;
import java.util.ArrayDeque;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.stream.Collectors;

/**
 * Android's own search for services, over Wi-Fi and Ethernet only. <b>Not tested by the unit tests:</b> they feed in
 * what it would say. Use it only on the thread of the Handler.
 */
final class NearbyNetwork implements Nearby.Ears {
    static final String TYPE = "_cassist._tcp";
    private static final int NETWORK_MS = 1000;

    private final NsdManager services;
    private final ConnectivityManager connectivity;
    private final WifiManager wifi;
    private final Handler handler;
    private Search search;

    NearbyNetwork(Context context, Handler handler) {
        services = context.getSystemService(NsdManager.class);
        connectivity = context.getSystemService(ConnectivityManager.class);
        wifi = context.getApplicationContext().getSystemService(WifiManager.class);
        this.handler = handler;
    }

    @Override public void start(Nearby.Heard heard) {
        stop();
        search = new Search(heard);
        search.begin();
    }

    @Override public void stop() {
        var old = search;
        search = null;
        if (old != null) old.end();
    }

    @Override public Nearby.Ways ways() {
        var own = new LinkedHashMap<Network, List<Subnet>>();
        if (search != null) for (var network : search.networks) {
            var link = connectivity.getLinkProperties(network);
            if (link != null) own.put(network, link.getLinkAddresses().stream().map(one -> new Subnet(one.getAddress(), one.getPrefixLength())).collect(Collectors.toList()));
        }
        return places -> {
            var ways = new LinkedHashMap<LocalOrigin, DirectLocalSession.Binding>();
            for (var place : places) own.forEach((network, subnets) -> {
                var address = place.literal();
                if (address != null && !ways.containsKey(place) && subnets.stream().anyMatch(one -> one.holds(address)))
                    ways.put(place, DirectLocalSession.Binding.revocable(network.getSocketFactory(), address));
            });
            return ways;
        };
    }

    private static NetworkRequest home() {
        return new NetworkRequest.Builder().clearCapabilities().addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET).build();
    }

    private final class Search extends ConnectivityManager.NetworkCallback {
        private final Nearby.Heard heard;
        private final Set<Network> networks = new HashSet<>();
        private final Runnable alone = this::alone;
        private Finder finder;
        private boolean registered;

        Search(Nearby.Heard heard) { this.heard = heard; }

        void begin() {
            handler.postDelayed(alone, NETWORK_MS); // Android says only which networks there are, never that there is none.
            try { connectivity.registerNetworkCallback(home(), this, handler); registered = true; }
            catch (RuntimeException tooMany) { handler.post(this::listen); }
        }

        void end() {
            handler.removeCallbacks(alone);
            if (registered) connectivity.unregisterNetworkCallback(this);
            quiet();
        }

        private boolean over() { return search != this; }
        private void alone() { if (networks.isEmpty()) heard.network(false); }

        @Override public void onAvailable(Network network) {
            if (over()) return;
            networks.add(network);
            heard.network(true);
            if (!over()) listen();
        }

        @Override public void onLost(Network network) {
            if (over()) return;
            networks.remove(network);
            quiet(); // What was found there may be gone with it.
            heard.network(!networks.isEmpty());
            if (!over() && !networks.isEmpty()) listen();
        }

        private void listen() { if (!over() && finder == null) finder = new Finder(heard); }
        private void quiet() { if (finder != null) finder.end(); finder = null; }
    }

    /** One search of Android. Its answers can come on another thread, and after its end. */
    private final class Finder implements NsdManager.DiscoveryListener {
        private final Nearby.Heard heard;
        private final WifiManager.MulticastLock lock;
        private final Map<String, NsdManager.ServiceInfoCallback> followed = new HashMap<>();
        private final ArrayDeque<NsdServiceInfo> waiting = new ArrayDeque<>();
        private boolean ended, asking;

        Finder(Nearby.Heard heard) {
            this.heard = heard;
            // Newer versions do this themselves while the app is seen.
            lock = Build.VERSION.SDK_INT < 34 && SdkExtensions.getExtensionVersion(Build.VERSION_CODES.TIRAMISU) < 7 ? wifi.createMulticastLock("Cassist search") : null;
            if (lock != null) lock.setReferenceCounted(false);
            try {
                if (lock != null) lock.acquire();
                if (Build.VERSION.SDK_INT >= 33) services.discoverServices(TYPE, NsdManager.PROTOCOL_DNS_SD, home(), handler::post, this);
                else services.discoverServices(TYPE, NsdManager.PROTOCOL_DNS_SD, this);
            } catch (RuntimeException refused) { ended = true; release(); } // Then the screen says that there is none.
        }

        void end() {
            if (ended) return;
            ended = true;
            release();
            if (Build.VERSION.SDK_INT >= 34) for (var one : followed.values()) quietly(() -> services.unregisterServiceInfoCallback(one));
            quietly(() -> services.stopServiceDiscovery(this));
        }

        private void release() { if (lock != null && lock.isHeld()) lock.release(); }

        private void quietly(Runnable work) {
            try { work.run(); } catch (IllegalArgumentException notRegistered) { return; } // It failed before it began.
        }

        private void later(Runnable work) { handler.post(() -> { if (!ended) work.run(); }); }

        @Override public void onServiceFound(NsdServiceInfo service) { later(() -> ask(service)); }

        @Override public void onServiceLost(NsdServiceInfo service) {
            later(() -> {
                String name = service.getServiceName();
                waiting.removeIf(one -> name.equals(one.getServiceName()));
                var callback = followed.remove(name);
                if (Build.VERSION.SDK_INT >= 34 && callback != null) quietly(() -> services.unregisterServiceInfoCallback(callback));
                heard.gone(name);
            });
        }

        private void ask(NsdServiceInfo service) {
            if (Build.VERSION.SDK_INT >= 34) follow(service);
            else if (waiting.size() < Nearby.MOST) { waiting.add(service); next(); }
        }

        private void follow(NsdServiceInfo service) {
            String name = service.getServiceName();
            if (Build.VERSION.SDK_INT < 34 || followed.containsKey(name) || followed.size() >= Nearby.MOST) return;
            var callback = new NsdManager.ServiceInfoCallback() {
                @Override public void onServiceInfoCallbackRegistrationFailed(int error) { later(() -> followed.remove(name, this)); }
                @Override public void onServiceUpdated(NsdServiceInfo info) {
                    later(() -> { if (followed.get(name) == this) heard.says(name, Offer.of(name, info.getHostAddresses(), info.getPort(), info.getAttributes())); });
                }
                @Override public void onServiceLost() { later(() -> { if (followed.get(name) == this) heard.gone(name); }); }
                @Override public void onServiceInfoCallbackUnregistered() { }
            };
            followed.put(name, callback);
            services.registerServiceInfoCallback(service, handler::post, callback);
        }

        /** Before Android 14: one question at a time, and one address in the answer. */
        @SuppressWarnings("deprecation") @SuppressLint("NewApi")
        private void next() {
            if (asking || waiting.isEmpty()) return;
            asking = true;
            var service = waiting.remove();
            String name = service.getServiceName();
            services.resolveService(service, new NsdManager.ResolveListener() {
                @Override public void onResolveFailed(NsdServiceInfo info, int error) { answered(() -> { }); }
                @Override public void onServiceResolved(NsdServiceInfo info) {
                    InetAddress host = info.getHost();
                    answered(() -> heard.says(name, Offer.of(name, host == null ? List.of() : List.of(host), info.getPort(), info.getAttributes())));
                }
                private void answered(Runnable work) { later(() -> { asking = false; work.run(); if (!ended) next(); }); }
            });
        }

        @Override public void onStartDiscoveryFailed(String type, int error) { later(() -> { ended = true; release(); }); }
        @Override public void onStopDiscoveryFailed(String type, int error) { }
        @Override public void onDiscoveryStarted(String type) { }
        @Override public void onDiscoveryStopped(String type) { }
    }
}
