package android.net;

import java.util.List;

public record LinkProperties(String getInterfaceName, List<LinkAddress> getLinkAddresses,
                             List<RouteInfo> getRoutes, IpPrefix getNat64Prefix) {}
