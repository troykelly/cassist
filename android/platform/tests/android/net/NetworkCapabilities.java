package android.net;

public final class NetworkCapabilities {
    public static final int NET_CAPABILITY_NOT_VPN = 15;
    public static final int TRANSPORT_WIFI = 1;
    public static final int TRANSPORT_ETHERNET = 3;
    private final boolean notVpn;
    private final int[] transports;
    public NetworkCapabilities(boolean notVpn, int... transports) { this.notVpn = notVpn; this.transports = transports.clone(); }
    public boolean hasCapability(int capability) { return capability == NET_CAPABILITY_NOT_VPN && notVpn; }
    public int[] getTransportTypes() { return transports.clone(); }
}
