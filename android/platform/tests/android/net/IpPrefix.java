package android.net;

import java.net.InetAddress;

public record IpPrefix(InetAddress getAddress, int getPrefixLength) {
    boolean matches(InetAddress peer) {
        byte[] address = getAddress.getAddress(), other = peer.getAddress();
        if (address.length != other.length) return false;
        for (int bit = 0; bit < getPrefixLength; bit++) {
            if (((address[bit / 8] ^ other[bit / 8]) & (128 >>> (bit % 8))) != 0) return false;
        }
        return true;
    }
}
