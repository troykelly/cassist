package app.cassist.android;

import java.net.InetAddress;

/** A network that this phone itself is in: its own address there, and how many of its bits all have in common. */
record Subnet(InetAddress own, int prefix) {
    boolean holds(InetAddress other) {
        byte[] mine = own.getAddress(), its = other.getAddress();
        if (mine.length != its.length || prefix < 1 || prefix > 8 * mine.length || own.equals(other)) return false;
        for (int bit = 0; bit < prefix; bit++)
            if (((mine[bit / 8] ^ its[bit / 8]) & 128 >> bit % 8) != 0) return false;
        return true;
    }
    @Override public String toString() { return "Subnet"; }
}
