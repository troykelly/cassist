package android.net;

import android.os.Handler;

public class ConnectivityManager {
    public void registerNetworkCallback(NetworkRequest request, NetworkCallback callback, Handler handler) {
        throw new AssertionError("Expected explicit test registration");
    }
    public void unregisterNetworkCallback(NetworkCallback callback) { throw new AssertionError("Unexpected removal"); }

    public static class NetworkCallback {
        public void onAvailable(Network network) {}
        public void onCapabilitiesChanged(Network network, NetworkCapabilities caps) {}
        public void onLinkPropertiesChanged(Network network, LinkProperties link) {}
        public void onBlockedStatusChanged(Network network, boolean blocked) {}
        public void onLost(Network network) {}
        public void onUnavailable() {}
    }
}
