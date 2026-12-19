package android.net;

import java.net.InetAddress;

public record RouteInfo(IpPrefix getDestination, String getInterface, boolean hasGateway, int getType) {
    public static final int RTN_UNICAST = 1;
    public boolean isDefaultRoute() { return getDestination.getPrefixLength() == 0; }
    public boolean matches(InetAddress peer) { return getDestination.matches(peer); }
}
