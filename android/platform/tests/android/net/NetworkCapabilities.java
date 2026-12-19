package android.net;

public final class NetworkCapabilities {
    public static final int NET_CAPABILITY_NOT_VPN = 15;
    public static final int NET_CAPABILITY_TRUSTED = 14;
    public static final int NET_CAPABILITY_NOT_RESTRICTED = 13;
    public static final int TRANSPORT_CELLULAR = 0;
    public static final int TRANSPORT_WIFI = 1;
    public static final int TRANSPORT_BLUETOOTH = 2;
    public static final int TRANSPORT_ETHERNET = 3;
    public static final int TRANSPORT_VPN = 4;
    public static final int TRANSPORT_WIFI_AWARE = 5;
    public static final int TRANSPORT_LOWPAN = 6;
    public static final int TRANSPORT_USB = 8;
    public static final int TRANSPORT_THREAD = 9;
    public static final int TRANSPORT_SATELLITE = 10;
    private final boolean notVpn;
    private final boolean trusted, unrestricted;
    private final int[] transports;
    public NetworkCapabilities(boolean notVpn, int... transports) { this(notVpn, true, true, transports); }
    public NetworkCapabilities(boolean notVpn, boolean trusted, boolean unrestricted, int... transports) {
        this.notVpn = notVpn; this.trusted = trusted; this.unrestricted = unrestricted;
        this.transports = transports.clone();
    }
    public boolean hasCapability(int capability) {
        return switch (capability) {
            case NET_CAPABILITY_NOT_VPN -> notVpn;
            case NET_CAPABILITY_TRUSTED -> trusted;
            case NET_CAPABILITY_NOT_RESTRICTED -> unrestricted;
            default -> false;
        };
    }
    public boolean hasTransport(int transport) {
        for (int candidate : transports) if (candidate == transport) return true;
        return false;
    }
}
