package app.cassist.android;

import java.util.Collection;
import java.util.Comparator;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.stream.Collectors;

/**
 * Looks for Cassists in the home network, only between {@link #start} and {@link #stop}, which is while its screen is
 * seen. It connects to none of them. Everything runs on the main thread.
 */
final class Nearby {
    /** {@link NearbyNetwork} in the app; tests feed in what the network says. */
    interface Ears {
        void start(Heard heard);
        /** Nothing is heard any more after this. */
        void stop();
        /** How to reach the networks in which it hears now. Asked before {@link #stop}. */
        Ways ways();
    }

    /** One way to each of these that lies in a network of this phone itself, and none to any other. */
    interface Ways { Map<LocalOrigin, DirectLocalSession.Binding> to(Collection<LocalOrigin> places); }

    interface Heard {
        /** Whether the phone is in a Wi-Fi or Ethernet network. The answer comes at once, and with each change. */
        void network(boolean there);
        /** New, or changed. Null: not one for this app any more. */
        void says(String service, Offer offer);
        void gone(String service);
    }

    enum State { LOOKING, FOUND, NONE, NO_NETWORK }

    /** After this it says that there is none, and goes on listening. */
    static final int PATIENCE_MS = 6000;
    /** More than any home has, so that one device in the network cannot fill the phone. */
    static final int MOST = 32;

    private final Ears ears;
    private final PlayerRuntime.Later later;
    private final Runnable changed;
    /** In the order in which they were heard last. */
    private final Map<String, Offer> offers = new LinkedHashMap<>();
    /** Names of those that this phone is or was paired with, by their key. No announcement changes them. */
    private Map<String, String> own = Map.of();
    private Object search;
    private Runnable patience = () -> { };
    private boolean network = true, waited;

    Nearby(Ears ears, PlayerRuntime.Later later, Runnable changed) {
        this.ears = ears;
        this.later = later;
        this.changed = changed;
    }

    /** Begins afresh. */
    void start() {
        stop();
        var mine = search = new Object();
        network = true;
        ears.start(new Heard() {
            private boolean old() { return search != mine; }
            @Override public void network(boolean there) {
                if (old() || there == network) return;
                network = there;
                offers.clear(); // Those of the network before.
                hurry();
                changed.run();
            }
            @Override public void says(String service, Offer offer) {
                if (offer == null) { gone(service); return; }
                if (old() || offers.size() >= MOST && !offers.containsKey(service)) return;
                var before = offers.remove(service);
                offers.put(service, offer);
                if (!Objects.equals(before, offer)) changed.run();
            }
            @Override public void gone(String service) { if (!old() && offers.remove(service) != null) changed.run(); }
        });
        if (search == mine) hurry();
    }

    private void hurry() {
        patience.run();
        waited = false;
        patience = later.call(PATIENCE_MS, () -> { waited = true; changed.run(); });
    }

    void stop() {
        if (search == null) return;
        search = null;
        patience.run();
        ears.stop();
        offers.clear();
    }

    State state() {
        return !network ? State.NO_NETWORK : !offers.isEmpty() ? State.FOUND : waited ? State.NONE : State.LOOKING;
    }

    /** One for each Cassist: first the known one, then by name, so that a row keeps its place while others come. */
    List<Offer> offers() {
        var each = new HashMap<String, Offer>();
        for (var one : offers.values()) each.merge(one.id(), one, Offer::and);
        each.replaceAll((id, one) -> own.containsKey(id) ? new Offer(id, own.get(id), one.at()) : one);
        return each.values().stream().sorted(Comparator.comparing((Offer one) -> !own(one.id())).thenComparing(Offer::name, String.CASE_INSENSITIVE_ORDER).thenComparing(Offer::id)).collect(Collectors.toList());
    }

    boolean nameTwice(Offer offer) { return offers().stream().filter(offer::sameName).count() > 1; }

    Ways ways() { return ears.ways(); }
    void own(Map<String, String> names) { own = Map.copyOf(names); }
    /** Its key is known from a pairing, so an address that answers with it is that of the same Cassist, or of a copy with a stolen key. */
    boolean own(String id) { return own.containsKey(id); }
}
