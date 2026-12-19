package android.net;

import java.net.InetAddress;

public record LinkAddress(InetAddress getAddress, int getPrefixLength) {}
