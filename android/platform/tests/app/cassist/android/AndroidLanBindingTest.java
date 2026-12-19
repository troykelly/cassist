package app.cassist.android;

import android.net.ConnectivityManager;
import android.net.IpPrefix;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.RouteInfo;
import android.os.Handler;
import android.os.Looper;

import java.net.InetAddress;
import java.net.Socket;
import java.net.UnknownHostException;
import java.util.ArrayList;
import java.util.List;
import java.util.Set;
import javax.net.SocketFactory;

public final class AndroidLanBindingTest {
    private static final InetAddress PEER = ip(192, 168, 2, 25);
    private static final InetAddress LOCAL = ip(192, 168, 2, 1);
    private static final RouteInfo DIRECT = route(ip(192, 168, 2, 0), 24, "wlan0", false, RouteInfo.RTN_UNICAST);
    private static final NetworkCapabilities WIFI = new NetworkCapabilities(true, NetworkCapabilities.TRANSPORT_WIFI);

    private static void check(boolean value) { if (!value) throw new AssertionError("Platform fixture invariant failed"); }

    private static InetAddress ip(int a, int b, int c, int d) {
        try { return InetAddress.getByAddress(new byte[]{(byte) a, (byte) b, (byte) c, (byte) d}); }
        catch (UnknownHostException impossible) { throw new AssertionError(impossible); }
    }

    private static RouteInfo route(InetAddress dst, int prefix, String iface, boolean gateway, int type) {
        return new RouteInfo(new IpPrefix(dst, prefix), iface, gateway, type);
    }

    private static LinkProperties link(RouteInfo... routes) {
        return new LinkProperties("wlan0", List.of(new LinkAddress(LOCAL, 24)), List.of(routes), null);
    }

    private static final class Manager extends ConnectivityManager {
        NetworkCallback active;
        int registered, removed;
        Runnable duringRegister;
        boolean rejectRegistration, rejectRemoval, failRuntime;

        @Override public void registerNetworkCallback(NetworkRequest request, NetworkCallback callback, Handler handler) {
            check(active == null && request.capabilities().equals(Set.of(NetworkCapabilities.NET_CAPABILITY_NOT_VPN,
                    NetworkCapabilities.NET_CAPABILITY_TRUSTED, NetworkCapabilities.NET_CAPABILITY_NOT_RESTRICTED)) &&
                    request.transports().equals(Set.of(NetworkCapabilities.TRANSPORT_WIFI, NetworkCapabilities.TRANSPORT_ETHERNET)));
            if (rejectRegistration) throw new SecurityException();
            if (failRuntime) throw new IllegalStateException();
            if (duringRegister != null) duringRegister.run();
            active = callback;
            registered++;
        }

        @Override public void unregisterNetworkCallback(NetworkCallback callback) {
            check(active == callback);
            removed++;
            if (rejectRemoval) throw new SecurityException();
            active = null;
        }
    }

    private static final class CountingFactory extends SocketFactory {
        private final java.util.concurrent.CountDownLatch attempted = new java.util.concurrent.CountDownLatch(1);
        private final java.util.concurrent.atomic.AtomicInteger calls = new java.util.concurrent.atomic.AtomicInteger();
        @Override public Socket createSocket() throws java.io.IOException {
            calls.incrementAndGet();
            attempted.countDown();
            throw new java.io.IOException("Synthetic bound factory refuses to dial");
        }
        @Override public Socket createSocket(String h, int p) { throw new AssertionError(); }
        @Override public Socket createSocket(String h, int p, InetAddress a, int q) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress a, int p) { throw new AssertionError(); }
        @Override public Socket createSocket(InetAddress a, int p, InetAddress b, int q) { throw new AssertionError(); }
    }

    private static final class Fixture implements AutoCloseable {
        final Looper lane = new Looper();
        final Handler handler = new Handler(lane);
        final Manager manager = new Manager();
        final CountingFactory sockets = new CountingFactory();
        final Network selected = new Network(1, sockets);
        final Network equal = new Network(1, sockets);
        final List<AndroidLanBinding.Ready> ready = new ArrayList<>();
        final List<ForegroundLibrary.State> states = new ArrayList<>();
        Runnable onSelect;
        Runnable onReady;
        final ForegroundLibrary owner = new ForegroundLibrary(() -> 0L, handler::post, state -> {
            states.add(state);
            if (state.stage() == ForegroundLibrary.Stage.SELECTED && onSelect != null) onSelect.run();
        });
        final AndroidLanBinding adapter = new AndroidLanBinding(manager, handler, owner, event -> {
            ready.add(event);
            if (onReady != null) onReady.run();
        });

        ConnectivityManager.NetworkCallback start() {
            check(adapter.select(selected, PEER) != null);
            return manager.active;
        }
        void snapshots(ConnectivityManager.NetworkCallback callback) {
            callback.onCapabilitiesChanged(equal, WIFI);
            callback.onLinkPropertiesChanged(equal, link(DIRECT));
            callback.onBlockedStatusChanged(equal, false);
            callback.onAvailable(equal);
        }
        @Override public void close() {
            lane.run(() -> { adapter.close(); owner.close(); });
            handler.drain();
        }
    }

    private static void exactTicketAndLoss() {
        try (var f = new Fixture()) {
            check(f.adapter.select(f.selected, PEER) == null);
            f.lane.run(() -> {
                var first = f.start();
                first.onAvailable(f.equal);
                first.onCapabilitiesChanged(f.equal, WIFI);
                first.onLinkPropertiesChanged(f.equal, link(DIRECT));
                first.onBlockedStatusChanged(new Network(2, f.sockets), false);
                check(f.ready.isEmpty() && f.sockets.calls.get() == 0);
                first.onBlockedStatusChanged(f.equal, false);
                first.onAvailable(f.equal);
                check(f.ready.size() == 1 && f.sockets.calls.get() == 0);
                var old = f.ready.get(0);
                var second = f.start();
                first.onLost(f.equal);
                check(f.manager.removed == 1 && !f.adapter.cancel(old.ticket()));
                f.snapshots(second);
                check(f.ready.size() == 2 && f.ready.get(1).selection() != old.selection());
                second.onLost(f.equal);
                second.onLost(f.equal);
                f.snapshots(second);
                check(f.manager.removed == 2 && f.ready.size() == 2 && f.sockets.calls.get() == 0);
                check(f.states.get(f.states.size() - 1).stage() == ForegroundLibrary.Stage.UNAVAILABLE);
            });
        }
    }

    private static void routeRefusal(LinkProperties properties) {
        try (var f = new Fixture()) {
            f.lane.run(() -> {
                var callback = f.start();
                callback.onLinkPropertiesChanged(f.equal, properties);
                f.snapshots(callback);
                check(f.ready.isEmpty() && f.manager.removed == 1 && f.sockets.calls.get() == 0);
            });
        }
    }

    private static void routeAndCapabilityPolicy() {
        routeRefusal(link(route(ip(0, 0, 0, 0), 0, "wlan0", true, RouteInfo.RTN_UNICAST)));
        routeRefusal(link(DIRECT, route(PEER, 32, "wlan0", true, RouteInfo.RTN_UNICAST)));
        routeRefusal(link(DIRECT, route(PEER, 32, "wlan0", false, 7)));
        routeRefusal(link(DIRECT, route(PEER, 32, "eth0", false, RouteInfo.RTN_UNICAST)));
        routeRefusal(link(DIRECT, DIRECT));
        routeRefusal(new LinkProperties("wlan0", List.of(new LinkAddress(PEER, 24)), List.of(DIRECT), null));
        routeRefusal(new LinkProperties("wlan0", List.of(new LinkAddress(LOCAL, 24)), List.of(DIRECT), new IpPrefix(ip(0, 0, 0, 0), 0)));
        var invalidCapabilities = new ArrayList<>(List.of(new NetworkCapabilities(false, NetworkCapabilities.TRANSPORT_WIFI),
                new NetworkCapabilities(true, false, true, NetworkCapabilities.TRANSPORT_WIFI),
                new NetworkCapabilities(true, true, false, NetworkCapabilities.TRANSPORT_WIFI),
                new NetworkCapabilities(true),
                new NetworkCapabilities(true, NetworkCapabilities.TRANSPORT_WIFI, NetworkCapabilities.TRANSPORT_ETHERNET)));
        for (int other : new int[]{NetworkCapabilities.TRANSPORT_CELLULAR, NetworkCapabilities.TRANSPORT_BLUETOOTH,
                NetworkCapabilities.TRANSPORT_VPN, NetworkCapabilities.TRANSPORT_WIFI_AWARE,
                NetworkCapabilities.TRANSPORT_LOWPAN, NetworkCapabilities.TRANSPORT_USB,
                NetworkCapabilities.TRANSPORT_THREAD, NetworkCapabilities.TRANSPORT_SATELLITE}) {
            invalidCapabilities.add(new NetworkCapabilities(true, other));
            invalidCapabilities.add(new NetworkCapabilities(true, NetworkCapabilities.TRANSPORT_WIFI, other));
            invalidCapabilities.add(new NetworkCapabilities(true, NetworkCapabilities.TRANSPORT_ETHERNET, other));
        }
        for (var invalid : invalidCapabilities) {
            try (var f = new Fixture()) {
                f.lane.run(() -> {
                    var callback = f.start();
                    callback.onCapabilitiesChanged(f.equal, invalid);
                    f.snapshots(callback);
                    check(f.ready.isEmpty() && f.manager.removed == 1);
                });
            }
        }
        try (var f = new Fixture()) {
            f.lane.run(() -> {
                var callback = f.start();
                f.snapshots(callback);
                callback.onCapabilitiesChanged(f.equal, new NetworkCapabilities(true,
                        NetworkCapabilities.TRANSPORT_WIFI, NetworkCapabilities.TRANSPORT_VPN));
                check(f.ready.size() == 1 && f.manager.removed == 1);
            });
        }
        try (var f = new Fixture()) {
            f.lane.run(() -> {
                var callback = f.start();
                f.snapshots(callback);
                callback.onCapabilitiesChanged(f.equal, new NetworkCapabilities(true, NetworkCapabilities.TRANSPORT_ETHERNET));
                check(f.ready.size() == 1 && f.manager.removed == 1);
                check(!f.owner.pair(f.ready.get(0).selection(), new byte[]{1}));
            });
        }
        try (var f = new Fixture()) {
            f.lane.run(() -> {
                check(f.adapter.select(f.selected, ip(127, 0, 0, 1)) == null);
                check(f.adapter.select(f.selected, ip(172, 15, 0, 1)) == null);
                check(f.adapter.select(f.selected, ip(169, 254, 0, 1)) == null);
                var callback = f.start();
                callback.onCapabilitiesChanged(f.equal, new NetworkCapabilities(true, NetworkCapabilities.TRANSPORT_ETHERNET));
                callback.onLinkPropertiesChanged(f.equal, link(route(ip(0, 0, 0, 0), 0, "wlan0", true, RouteInfo.RTN_UNICAST), DIRECT));
                callback.onAvailable(f.equal);
                callback.onBlockedStatusChanged(f.equal, false);
                check(f.ready.size() == 1);
                callback.onLinkPropertiesChanged(f.equal, new LinkProperties("wlan0",
                        List.of(new LinkAddress(ip(192, 168, 2, 3), 24)), List.of(DIRECT), null));
                check(f.manager.removed == 1 && f.ready.size() == 1);
            });
        }
    }

    private static void disposalAndRefusals() {
        try (var f = new Fixture()) {
            f.lane.run(() -> {
                var ticket = f.adapter.select(f.selected, PEER);
                check(ticket != null);
                var callback = f.manager.active;
                callback.onAvailable(f.equal);
                check(f.adapter.cancel(ticket) && !f.adapter.cancel(ticket));
                f.snapshots(callback);
                check(f.manager.removed == 1 && f.ready.isEmpty());
            });
        }
        try (var f = new Fixture()) {
            f.lane.run(() -> {
                f.manager.rejectRegistration = true;
                check(f.adapter.select(f.selected, PEER) == null);
                f.manager.rejectRegistration = false;
                f.manager.failRuntime = true;
                check(f.adapter.select(f.selected, PEER) == null);
                f.manager.failRuntime = false;
                // Disposal wins before the simulated system service returns successfully.
                f.manager.duringRegister = f.adapter::dispose;
                check(f.adapter.select(f.selected, PEER) == null);
                check(f.manager.registered == 1 && f.manager.removed == 1 && f.manager.active == null && f.ready.isEmpty());
            });
        }
        try (var f = new Fixture()) {
            f.lane.run(() -> f.snapshots(f.start()));
            var issued = f.ready.get(0);
            int events = f.states.size();
            f.adapter.dispose(); // No foreground Handler progress, even though already selected.
            check(f.manager.removed == 1 && f.states.size() == events);
            f.lane.run(() -> {
                check(!f.owner.pair(issued.selection(), new byte[]{1}) && !f.owner.connect(issued.selection()));
                check(f.adapter.select(f.selected, PEER) == null);
            });
        }
        try (var f = new Fixture()) {
            f.onSelect = f.adapter::close;
            f.lane.run(() -> f.snapshots(f.start()));
            check(f.ready.isEmpty() && f.manager.removed == 1);
        }
        try (var f = new Fixture()) {
            f.lane.run(() -> {
                var callback = f.start();
                f.manager.rejectRemoval = true;
                callback.onBlockedStatusChanged(f.equal, true);
                check(f.manager.removed == 1 && f.adapter.select(f.selected, PEER) == null && f.ready.isEmpty());
            });
        }
    }

    private static void callbackLaneAndUnavailable() {
        try (var f = new Fixture()) {
            var callback = new ConnectivityManager.NetworkCallback[1];
            f.lane.run(() -> callback[0] = f.start());
            f.snapshots(callback[0]); // Deliberately not on the selected Handler lane.
            callback[0].onUnavailable();
            check(f.ready.isEmpty() && f.manager.removed == 0);
            f.lane.run(() -> {
                callback[0].onUnavailable();
                f.snapshots(callback[0]);
                check(f.ready.isEmpty() && f.manager.removed == 1);
            });
        }
    }

    private static void admittedCallbackAndConcurrentDisposal() throws Exception {
        try (var f = new Fixture()) {
            var admitted = new java.util.concurrent.CountDownLatch(1);
            var disposed = new java.util.concurrent.CountDownLatch(1);
            f.onReady = () -> {
                admitted.countDown();
                try { check(disposed.await(3, java.util.concurrent.TimeUnit.SECONDS)); }
                catch (InterruptedException interrupted) { Thread.currentThread().interrupt(); throw new AssertionError(interrupted); }
                check(f.ready.size() == 1 && !f.owner.pair(f.ready.get(0).selection(), new byte[]{1}));
            };
            var task = new java.util.concurrent.FutureTask<Void>(() -> {
                check(admitted.await(3, java.util.concurrent.TimeUnit.SECONDS));
                f.adapter.dispose();
                disposed.countDown();
                return null;
            });
            var thread = new Thread(task); thread.setDaemon(true); thread.start();
            f.lane.run(() -> f.snapshots(f.start()));
            task.get(3, java.util.concurrent.TimeUnit.SECONDS);
            check(f.manager.removed == 1 && f.ready.size() == 1 && f.sockets.calls.get() == 0);
        }
    }

    private static void onlyExplicitPairUsesFactory() throws Exception {
        try (var f = new Fixture()) {
            f.lane.run(() -> {
                f.snapshots(f.start());
                check(f.ready.size() == 1 && f.sockets.calls.get() == 0);
                String zero = "A".repeat(43);
                var envelope = ("{\"version\":1,\"origin\":\"https://192.168.2.25\",\"spkiSha256\":\"" + zero +
                        "\",\"grant\":\"" + zero + "\"}").getBytes(java.nio.charset.StandardCharsets.US_ASCII);
                check(f.owner.pair(f.ready.get(0).selection(), envelope));
            });
            check(f.sockets.attempted.await(3, java.util.concurrent.TimeUnit.SECONDS));
            check(f.sockets.calls.get() == 1);
        }
    }

    private static void lossFencesBeforeQueuedUserIntent() {
        try (var f = new Fixture()) {
            f.lane.run(() -> f.snapshots(f.start()));
            var callback = f.manager.active;
            var issued = f.ready.get(0);
            f.handler.post(() -> callback.onBlockedStatusChanged(f.equal, true));
            f.handler.post(() -> {
                check(f.states.get(f.states.size() - 1).stage() == ForegroundLibrary.Stage.UNAVAILABLE);
                check(!f.owner.pair(issued.selection(), new byte[]{1}) && !f.owner.connect(issued.selection()));
            });
            f.handler.drain();
            check(f.manager.removed == 1 && f.sockets.calls.get() == 0);
        }
    }

    public static void main(String[] args) throws Exception {
        exactTicketAndLoss();
        routeAndCapabilityPolicy();
        disposalAndRefusals();
        callbackLaneAndUnavailable();
        admittedCallbackAndConcurrentDisposal();
        lossFencesBeforeQueuedUserIntent();
        onlyExplicitPairUsesFactory();
        System.out.println("Android selected LAN adapter JVM fixture passed");
    }
}
