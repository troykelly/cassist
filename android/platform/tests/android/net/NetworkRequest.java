package android.net;

import java.util.HashSet;
import java.util.Set;

public record NetworkRequest(Set<Integer> capabilities, Set<Integer> transports) {
    public static final class Builder {
        private final Set<Integer> capabilities = new HashSet<>(Set.of(13, 14, 15));
        private final Set<Integer> transports = new HashSet<>();
        public Builder clearCapabilities() { capabilities.clear(); return this; }
        public Builder addCapability(int id) { capabilities.add(id); return this; }
        public Builder addTransportType(int id) { transports.add(id); return this; }
        public NetworkRequest build() { return new NetworkRequest(Set.copyOf(capabilities), Set.copyOf(transports)); }
    }
}
