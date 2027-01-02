package app.cassist.android;

import app.cassist.android.Player.NotConnected;
import app.cassist.android.Player.Refusal;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.TimeUnit;
import java.util.function.BiFunction;
import java.util.function.Consumer;
import java.util.function.LongSupplier;
import java.util.function.Supplier;

/**
 * Finds the paired Cassist again at another address: "Following a new address" in api/v1/README.md. An announcement is
 * only a hint. Each connection proves key and address before the token leaves, and only one that works is stored.
 *
 * <p>That what answers is not this Cassist is said only of the stored address at which it was proven last: another device
 * can have the old address for good, and anybody at home can announce one.
 *
 * <p>One attempt of {@link RouterSession} is one round here: the address of the pairing, then the followed one, then at
 * most one new one, one after the other. Everything runs on the lane. Keep this object as long as the pairing: a reload
 * must not begin the count anew.
 */
final class Follow implements RouterConnection.Connector {
    /** New addresses in any ten minutes. */
    static final int MOST = 4;
    private static final long SOON = seconds(15), LONG = seconds(600), PROVEN = seconds(1200), PAUSE = seconds(2), PERSON = seconds(60);

    /** What is known of a new address that was tried. */
    private static final class Tried {
        long at, notBefore, retryAfter;
        /** It was busy, so one more try does not count. */
        boolean free;
    }

    private enum Where { TRUSTED, FOLLOWED, NEW }

    private final BiFunction<LocalOrigin, Supplier<DirectLocalSession.Binding>, RouterConnection.Connector> lines;
    private final LocalOrigin trusted;
    private final Supplier<DirectLocalSession.Binding> home;
    private final String id;
    private final Nearby.Ears ears;
    private final LongSupplier nanos;
    private final Random random;
    private final Consumer<LocalOrigin> save;
    private LocalOrigin followed;
    /** The key was proven last at the followed address, not at the one of the pairing. */
    private boolean moved;
    /** It has no access for now, and until when that needs no new answer. */
    private String noAccess;
    private long noAccessUntil;
    private final Map<String, Offer> offers = new HashMap<>();
    private final Map<LocalOrigin, Tried> tried = new HashMap<>();
    private final ArrayDeque<Long> counted = new ArrayDeque<>();
    /** The stored addresses wait as long as they asked. */
    private final Map<LocalOrigin, Long> asked = new HashMap<>();
    private Object listening;
    private boolean busy;
    /** Where the right key asked to wait, and when. It counts until the next answer there, and not for ever. */
    private final Map<LocalOrigin, Long> proven = new HashMap<>();
    private Long quietUntil, person;
    private Round round;

    /**
     * @param lines one attempt at one address, through the given network
     * @param home the network that leads to the address of the pairing
     * @param id the key of the paired Cassist
     * @param moved whether <code>save</code> was told the followed address last, not the one of the pairing
     * @param save is told where it works, when that is another place than the last time: a new address, or one of the two known
     */
    Follow(BiFunction<LocalOrigin, Supplier<DirectLocalSession.Binding>, RouterConnection.Connector> lines, LocalOrigin trusted, LocalOrigin followed, boolean moved,
           Supplier<DirectLocalSession.Binding> home, String id, Nearby.Ears ears, LongSupplier nanos, Random random, Consumer<LocalOrigin> save) {
        this.lines = lines;
        this.trusted = trusted;
        this.followed = followed;
        this.moved = moved && followed != null;
        this.home = home;
        this.id = id;
        this.ears = ears;
        this.nanos = nanos;
        this.random = random;
        this.save = save;
    }

    LocalOrigin followed() { return followed; }

    @Override public RouterLink.Opening open(RouterReader reader, RouterLink.Events events) {
        if (round != null && !round.over) round.cancel(); // A late answer to it saves nothing.
        round = new Round(reader, events);
        if (followed != null) listen(); // The way there is known only while it hears.
        round.next();
        return new RouterLink.Opening(round.result, round::cancel);
    }

    /** Nobody looks any more. */
    @Override public void rest() {
        if (listening == null) return;
        listening = null;
        offers.clear();
        ears.stop();
    }

    /** A person can clear failure penalties once a minute, but not a server's Retry-After. */
    @Override public void person() {
        if (person != null && now() - person < PERSON) return;
        person = now();
        counted.clear();
        for (var one : tried.values()) if (one.notBefore - one.at > SOON) one.notBefore = one.at + SOON;
    }

    private void listen() {
        if (listening != null || !home(trusted)) return;
        var mine = listening = new Object();
        ears.start(new Nearby.Heard() {
            private boolean old() { return listening != mine; }
            @Override public void network(boolean there) { if (!old() && !there) offers.clear(); }
            @Override public void says(String service, Offer offer) {
                if (old()) return;
                if (offer == null || !offer.id().equals(id)) offers.remove(service);
                else if (offers.size() < Nearby.MOST || offers.containsKey(service)) offers.put(service, offer);
            }
            @Override public void gone(String service) { if (!old()) offers.remove(service); }
        });
    }

    /** One of the networks at home, as an IP address. From anywhere else nobody follows. */
    private static boolean home(LocalOrigin place) {
        InetAddress address = place.literal();
        return address != null && (address instanceof Inet4Address ? address.isSiteLocalAddress() : (address.getAddress()[0] & 254) == 252);
    }

    private long now() { return nanos.getAsLong(); }
    private static long seconds(long seconds) { return TimeUnit.SECONDS.toNanos(seconds); }

    // One new address

    private record Choice(LocalOrigin place, DirectLocalSession.Binding way, boolean free) { }

    private Choice choose() {
        if (listening == null) return null;
        long now = now();
        while (!counted.isEmpty() && now - counted.getFirst() >= LONG) counted.removeFirst();
        // Even a capped Retry-After gets its free turn. Forget an unused turn
        // after one more counting window, even if the announcement disappeared.
        tried.values().removeIf(one -> now - one.at >= LONG && now - one.notBefore >= 0
                && now - one.retryAfter >= (one.free ? LONG : 0));
        var places = new ArrayList<LocalOrigin>();
        for (var offer : offers.values()) for (var place : offer.at()) if (!place.equals(trusted) && !place.equals(followed)) places.add(place);
        var ways = ears.ways().to(places);
        List<LocalOrigin> free = new ArrayList<>(), fresh = new ArrayList<>(), again = new ArrayList<>();
        for (var place : ways.keySet()) {
            var before = tried.get(place);
            if (before == null) fresh.add(place);
            else if (now - before.notBefore >= 0 && now - before.retryAfter >= 0) (before.free ? free : again).add(place);
        }
        var from = !free.isEmpty() ? free : counted.size() >= MOST ? List.<LocalOrigin>of() : !fresh.isEmpty() ? fresh : again;
        if (from.isEmpty()) return null;
        var place = from.get(random.nextInt(from.size()));
        return new Choice(place, ways.get(place), from == free);
    }

    /** The engine asked to wait. An answer without that was none. */
    private static boolean busy(NotConnected refused) { return refused.refusal == Refusal.UNAVAILABLE && refused.retryAfterMs > 0; }
    private static long waits(NotConnected refused) { return Math.min(LONG, TimeUnit.MILLISECONDS.toNanos(Math.min(refused.retryAfterMs, 600_000))); }

    private final class Round {
        final RouterReader reader;
        final RouterLink.Events events;
        final CompletableFuture<RouterConnection> result = new CompletableFuture<>();
        private final boolean quiet = quietUntil != null && now() - quietUntil < 0;
        /** Who has only begun to listen says nothing bad yet. */
        private final boolean deaf = listening == null;
        private boolean firstBusy;
        private int step;
        private boolean over;
        private final Map<Where, Refusal> said = new HashMap<>();
        private Runnable current = () -> { };

        Round(RouterReader reader, RouterLink.Events events) { this.reader = reader; this.events = events; }

        void cancel() {
            over = true;
            current.run();
        }

        void next() {
            while (!over) switch (step++) {
                case 0: if (stored(trusted, Where.TRUSTED)) return; break;
                case 1: if (followed != null && stored(followed, Where.FOLLOWED)) return; break;
                case 2:
                    listen(); // For the next round, if it has not heard before.
                    var choice = quiet || firstBusy ? null : choose();
                    if (choice != null) { fresh(choice); return; }
                    break;
                default: end(); return;
            }
        }

        private boolean stored(LocalOrigin place, Where where) {
            Long until = asked.get(place);
            if (until != null && now() - until < 0) return false;
            asked.remove(place);
            attempt(place, where == Where.TRUSTED ? home : () -> ears.ways().to(List.of(place)).get(place), where, refused -> {
                if (!busy(refused)) return;
                asked.put(place, now() + waits(refused));
                if (!busy) {
                    busy = firstBusy = true; // It is there and only has much to do, so look nowhere else yet.
                    quietUntil = now() + PAUSE;
                }
            });
            return true;
        }

        private void fresh(Choice choice) {
            var mine = tried.computeIfAbsent(choice.place(), any -> new Tried());
            mine.at = now();
            mine.retryAfter = mine.at;
            mine.free = false;
            if (!choice.free()) counted.addLast(mine.at);
            attempt(choice.place(), choice::way, Where.NEW, refused -> {
                boolean first = busy(refused) && !choice.free();
                mine.free = first;
                // Without an answer and without a certificate, nothing is known about it.
                boolean silent = refused.refusal == Refusal.UNAVAILABLE && !busy(refused);
                long answered = now();
                mine.retryAfter = answered + (busy(refused) ? waits(refused) : 0);
                mine.notBefore = answered + (silent || first ? SOON : LONG);
            });
        }

        private void attempt(LocalOrigin place, Supplier<DirectLocalSession.Binding> way, Where where, Consumer<NotConnected> failed) {
            RouterLink.Opening opening;
            try { opening = lines.apply(place, way).open(reader, events); }
            catch (RuntimeException broken) { failed(place, where, failed, new NotConnected(Refusal.UNAVAILABLE, 0)); return; }
            current = opening.cancel();
            opening.link().whenComplete((link, error) -> {
                if (over) { // cancel() came first, so nothing is saved. Who asked closes it, because a phone has one connection.
                    if (link != null) result.complete(link); else result.completeExceptionally(error);
                } else if (link != null) works(place, where, link);
                else {
                    var cause = error instanceof CompletionException && error.getCause() != null ? error.getCause() : error;
                    failed(place, where, failed, cause instanceof NotConnected refused ? refused : new NotConnected(Refusal.UNAVAILABLE, 0));
                }
            });
        }

        private void works(LocalOrigin place, Where where, RouterConnection link) {
            over = true;
            busy = false;
            quietUntil = null;
            asked.clear();
            noAccess = null;
            proven.clear();
            if (where == Where.NEW) followed = place;
            boolean now = where != Where.TRUSTED;
            if (where == Where.NEW || now != moved) save.accept(place);
            moved = now;
            rest();
            result.complete(link);
        }

        private void failed(LocalOrigin place, Where where, Consumer<NotConnected> then, NotConnected refused) {
            if (refused.refusal != Refusal.UNAVAILABLE) said.put(where, refused.refusal);
            if (busy(refused)) proven.put(place, now());
            else if (refused.refusal != Refusal.UNAVAILABLE) proven.remove(place); // Silence is no answer.
            if (refused.noAccess != null) {
                noAccess = refused.noAccess;
                noAccessUntil = now() + waits(refused);
            }
            then.accept(refused);
            // Without a followed address, only the address of the pairing has a say, and these two are final there.
            if (where == Where.TRUSTED && followed == null && (refused.refusal == Refusal.UNAUTHORIZED || refused.refusal == Refusal.UPDATE_NEEDED)) {
                over = true;
                result.completeExceptionally(refused);
            } else next();
        }

        /** No address worked. */
        private void end() {
            over = true;
            boolean gone = said.get(Where.TRUSTED) == Refusal.UNAUTHORIZED && said.get(Where.FOLLOWED) == Refusal.UNAUTHORIZED;
            proven.values().removeIf(at -> now() - at >= PROVEN);
            boolean wrong = said.get(moved ? Where.FOLLOWED : Where.TRUSTED) == Refusal.NOT_CONFIRMED && proven.isEmpty() && !(deaf && listening != null);
            // What any other device says of itself is no news for the person.
            var why = said.containsValue(Refusal.UNAUTHORIZED) ? Refusal.UNAUTHORIZED : said.containsValue(Refusal.UPDATE_NEEDED) ? Refusal.UPDATE_NEEDED
                    : wrong ? Refusal.NOT_CONFIRMED : Refusal.UNAVAILABLE;
            boolean known = why == Refusal.UNAVAILABLE && noAccess != null && now() - noAccessUntil < 0;
            result.completeExceptionally(new NotConnected(why, 0, !gone, known ? noAccess : null));
        }
    }
}
