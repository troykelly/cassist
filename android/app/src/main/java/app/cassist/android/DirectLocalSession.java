package app.cassist.android;

import java.io.IOException;
import java.net.InetAddress;
import java.net.Socket;
import java.net.URI;
import java.util.List;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;
import java.util.function.Function;
import java.util.function.LongSupplier;
import javax.net.SocketFactory;
import javax.net.ssl.SSLException;

/** Owns one selected engine's direct application session. No remote transport or implicit retry. */
final class DirectLocalSession implements AutoCloseable {
    // Only the trusted platform adapter supplies the selected LAN binding.
    static final class Binding {
        private final SocketFactory network;
        private final InetAddress address;
        private final boolean revocable;
        private volatile boolean valid = true;
        private Transport active;

        Binding(SocketFactory network, InetAddress address) { this(network, address, false); }
        static Binding revocable(SocketFactory network, InetAddress address) { return new Binding(network, address, true); }

        private Binding(SocketFactory network, InetAddress address, boolean revocable) {
            this.network = Objects.requireNonNull(network);
            this.address = Objects.requireNonNull(address);
            this.revocable = revocable;
            if (address.isAnyLocalAddress() || address.isMulticastAddress())
                throw new IllegalArgumentException("Invalid selected LAN address");
        }

        SocketFactory network() { return network; }
        InetAddress address() { return address; }
        boolean valid() { return valid; }
        void requireValid() throws IOException { if (!valid) throw new IOException("Network selection invalidated"); }

        synchronized boolean awaitUntil(long next, BooleanSupplier cancelled) {
            while (valid && !cancelled.getAsBoolean()) {
                long left = next - System.nanoTime();
                if (left <= 0) return true;
                try { TimeUnit.NANOSECONDS.timedWait(this, left); }
                catch (InterruptedException interrupted) { Thread.currentThread().interrupt(); return false; }
            }
            return false;
        }

        synchronized void wakeWaiters() { notifyAll(); }

        /** Off-lane: marks this exact selection permanently invalid before closing its socket. */
        void invalidate() {
            Transport held;
            synchronized (this) {
                if (!revocable || !valid) return;
                valid = false;
                // An unpublished factory still owns its reservation and will
                // dispose its eventual socket itself. An open handle has one closer.
                held = active == null || active.socket == null ? null : active;
                notifyAll();
            }
            if (held != null) held.close();
        }

        Transport acquire() throws IOException {
            var reservation = new Transport();
            synchronized (this) {
                requireValid();
                if (revocable && active != null) throw new IOException("Network transport already reserved");
                if (revocable) active = reservation;
            }
            boolean accepted = false;
            try {
                var socket = Objects.requireNonNull(network.createSocket());
                synchronized (this) {
                    reservation.socket = socket;
                    requireValid();
                    if (revocable && active != reservation) throw new IOException("Network reservation retired");
                    accepted = true;
                }
                return reservation;
            } finally { if (!accepted) reservation.close(); }
        }

        private static void closeSocket(Socket socket) {
            if (socket != null) try { socket.close(); } catch (IOException ignored) { }
        }

        final class Transport implements AutoCloseable {
            private Socket socket;
            private boolean closing;
            Socket socket() { return socket; }
            @Override public void close() {
                synchronized (Binding.this) {
                    if (closing) return;
                    closing = true;
                }
                try { closeSocket(socket); }
                finally { synchronized (Binding.this) { if (active == this) active = null; } }
            }
        }
    }

    // Separate identity-only handles. Stale callbacks need not carry credentials or sockets.
    static final class Authority { private Authority() {} }
    static final class Selection { private Selection() {} }

    private record Paired(LocalOrigin origin, String pin, String bearer, String instance, Binding receiptBinding) {
        Paired {
            Objects.requireNonNull(origin);
            Objects.requireNonNull(pin);
            Objects.requireNonNull(instance);
            if (!pin.matches("[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]") ||
                    !Objects.requireNonNull(bearer).matches("[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]") ||
                    !instance.matches("[A-Za-z0-9_-]{1,64}"))
                throw new IllegalArgumentException("Invalid paired authority");
        }
    }

    record View(List<String> sessions, SessionWatch.Detail detail, boolean browse) {}
    static final class LibraryView { private LibraryView() {} }
    enum Stage { IDLE, CONNECTING, LIVE, RETIRING, UNAVAILABLE, DENIED, UNSUPPORTED }
    record Event(Stage stage, View view, QueueCommand.WriteState queueWrites) {}
    record LibraryEvent(Stage stage, LibraryView view) {}
    private final ConnectionRoutePolicy route;
    private final LongSupplier elapsed;
    private final QueueCommand.Guard commands;
    private final boolean libraryOnly;
    private final SelectionEvents events;
    private volatile Attempt current;
    private boolean closed;
    private Authority authority;
    private Paired paired;
    private URI authorityOrigin;
    private String authorityPin, authorityInstance;
    private Selection selection;
    private Binding binding;
    private boolean started;
    private Stage stage = Stage.IDLE;

    DirectLocalSession(LongSupplier elapsed) {
        this(elapsed, null);
    }

    DirectLocalSession(LongSupplier elapsed, SelectionEvents.Dispatcher dispatcher) {
        this(elapsed, dispatcher, false);
    }

    static DirectLocalSession libraryOnly(LongSupplier elapsed, SelectionEvents.Dispatcher dispatcher) {
        return new DirectLocalSession(elapsed, Objects.requireNonNull(dispatcher), true);
    }

    private DirectLocalSession(LongSupplier elapsed, SelectionEvents.Dispatcher dispatcher, boolean libraryOnly) {
        this.elapsed = Objects.requireNonNull(elapsed);
        this.libraryOnly = libraryOnly;
        commands = libraryOnly ? null : new QueueCommand.Guard();
        route = new ConnectionRoutePolicy(elapsed);
        events = dispatcher == null ? null : new SelectionEvents(dispatcher, this::close);
    }

    /** One observer. Caller serializes attach/detach/close with delivery on its presentation lane. */
    SelectionEvents.Subscription attach(Consumer<Event> observer) {
        if (libraryOnly || events == null) throw new IllegalStateException("No watch dispatcher");
        return attachLatest(observer, this::event);
    }

    SelectionEvents.Subscription attachLibrary(Consumer<LibraryEvent> observer) {
        if (!libraryOnly) throw new IllegalStateException("Not a library-only owner");
        return attachLatest(observer, this::libraryEvent);
    }

    private <T> SelectionEvents.Subscription attachLatest(Consumer<T> observer, java.util.function.Supplier<T> latest) {
        final SelectionEvents.Subscription attached;
        Objects.requireNonNull(observer);
        synchronized (this) {
            attached = events.attach(() -> {
                final T delivery;
                synchronized (this) { delivery = closed ? null : latest.get(); }
                if (delivery != null) observer.accept(delivery);
            });
        }
        kick();
        return attached;
    }

    void detach(SelectionEvents.Subscription observer) {
        if (events != null) events.detach(observer);
    }

    // Under the owner lock; no dispatcher or observer calls here.
    private void publish(Stage next) {
        stage = next;
        if (events != null) events.changed();
    }

    private Event event() {
        if (current == null) return new Event(stage, null, commands.writeState());
        // Owner -> watch -> guard. The watch never invokes its consumer under transmit.
        var sample = current.watch.presentation();
        if (!sample.live()) return new Event(Stage.RETIRING, null, sample.queueWrites());
        return new Event(stage, stage == Stage.LIVE ? current.view : null, sample.queueWrites());
    }

    private LibraryEvent libraryEvent() {
        if (current == null) return new LibraryEvent(stage, null);
        if (!current.watch.leaseLive()) return new LibraryEvent(Stage.RETIRING, null);
        return new LibraryEvent(stage, stage == Stage.LIVE ? current.libraryView : null);
    }

    private void kick() {
        if (events != null) events.kick();
    }

    /** Trusted pairing handoff only, never from discovery, a network callback or an HTTP reply.
     * The expected identity is the one captured at the start of the handoff; null is initial-only. */
    Authority acceptTrustedPairing(Authority expected, URI origin, String pin, String bearer, String instance) {
        if (libraryOnly) return null;
        return installPairing(expected, origin, pin, bearer, instance, null);
    }

    Authority acceptTrustedPairing(Authority expected, PairingClient.Credential credential) {
        if (!libraryOnly || credential == null || credential.engineInstance == null || !credential.binding.valid()) return null;
        return installPairing(expected, credential.origin, credential.pin, credential.bearer,
                credential.engineInstance, credential.binding);
    }

    private Authority installPairing(Authority expected, URI origin, String pin, String bearer, String instance, Binding receiptBinding) {
        var result = acceptPairing(expected, origin, pin, bearer, instance, receiptBinding);
        finishRetirement(result.retired());
        kick();
        return result.value();
    }

    private record Transition<T>(T value, Attempt retired) {}

    private synchronized Transition<Authority> acceptPairing(Authority expected, URI origin, String pin, String bearer, String instance, Binding receiptBinding) {
        if (closed || authority != expected) return new Transition<>(null, null);
        var next = new Paired(LocalOrigin.parse(origin), pin, bearer, instance, receiptBinding);
        if (authority != null && (!authorityOrigin.equals(origin) || !authorityInstance.equals(instance))) return new Transition<>(null, null);
        // An authority change must not transfer reconciliation to another pin.
        boolean newPin = authority != null && !Objects.equals(pin, authorityPin);
        var old = retire();
        publish(Stage.IDLE);
        if (newPin && commands != null && commands.uncertain()) {
            return new Transition<>(null, old);
        }
        paired = next;
        authorityOrigin = origin;
        authorityPin = pin;
        authorityInstance = instance;
        authority = new Authority();
        clearSelection();
        route.localTrustRestored();
        return new Transition<>(authority, old);
    }

    /** Select a network explicitly. A selection never starts I/O. */
    Selection selectNetwork(Authority expected, Selection previous, Binding next) {
        var result = bind(expected, previous, next);
        finishRetirement(result.retired());
        kick();
        return result.value();
    }

    private synchronized Transition<Selection> bind(Authority expected, Selection previous, Binding next) {
        if (closed || expected == null || expected != authority || paired == null || previous != selection) return new Transition<>(null, null);
        Objects.requireNonNull(next);
        if (!next.valid() || libraryOnly && paired.receiptBinding() != next) return new Transition<>(null, null);
        paired.origin().requireAddress(next.address());
        var old = retire();
        publish(Stage.IDLE);
        binding = next;
        started = false;
        return new Transition<>(selection = new Selection(), old);
    }

    /** Explicit user intent tied to the exact selected network and pairing revision. */
    CompletableFuture<View> connect(Selection expected, String selectedSession) {
        if (libraryOnly) return unavailable();
        try {
            var attempt = start(expected, selectedSession);
            return attempt == null ? unavailable() : checkReady(attempt, attempt.ready);
        }
        finally { kick(); }
    }

    CompletableFuture<LibraryView> connectLibrary(Selection expected) {
        if (!libraryOnly) return unavailable();
        try {
            var attempt = start(expected, null);
            return attempt == null ? unavailable() : checkReady(attempt, attempt.libraryReady);
        } finally { kick(); }
    }

    private synchronized Attempt start(Selection expected, String selectedSession) {
        if (closed || expected == null || expected != selection || binding == null || !binding.valid() || paired == null || started)
            return null;
        started = true;
        route.networkChanged(ConnectionRoutePolicy.Network.LOCAL_POSSIBLE);
        var state = route.state();
        if (state.phase() != ConnectionRoutePolicy.Phase.PROBE || state.lease().route != ConnectionRoutePolicy.Route.LOCAL) {
            publish(Stage.UNAVAILABLE);
            return null;
        }
        var attempt = new Attempt(state.lease(), selectedSession, binding);
        current = attempt;
        publish(Stage.CONNECTING);
        Binding selectedBinding = binding;
        Paired pairedAuthority = paired;
        var reader = new Thread(() -> run(attempt, selectedBinding, pairedAuthority), "Cassist direct connection");
        reader.setDaemon(true);
        reader.start();
        return attempt;
    }

    private static <T> CompletableFuture<T> checkReady(Attempt attempt, CompletableFuture<T> ready) {
        return ready.handleAsync((initial, failure) -> {
            if (failure != null || !attempt.watch.leaseLive())
                throw new java.util.concurrent.CompletionException(new IOException("Direct session unavailable"));
            return initial;
        });
    }

    synchronized View view() { return current == null || !current.watch.leaseLive() ? null : current.view; }

    Long observedSeconds(View observed) {
        return live(observed) != null && observed.detail() != null && elapsed.getAsLong() < observed.detail().observedUntil()
                ? observed.detail().seconds() : null;
    }

    Selection networkLost(Selection expected) {
        var result = loseNetwork(expected);
        finishRetirement(result.retired());
        kick();
        return result.value();
    }

    private synchronized Transition<Selection> loseNetwork(Selection expected) {
        if (expected == null || expected != selection || binding == null) return new Transition<>(null, null);
        binding = null;
        selection = new Selection();
        var old = retire();
        publish(Stage.UNAVAILABLE);
        return new Transition<>(selection, old);
    }

    Authority revoke(Authority expected) {
        var result = revokePairing(expected);
        finishRetirement(result.retired());
        kick();
        return result.value();
    }

    private synchronized Transition<Authority> revokePairing(Authority expected) {
        if (expected == null || expected != authority || paired == null) return new Transition<>(null, null);
        // Advance even while offline, invalidating already queued trusted handoffs.
        authority = new Authority();
        paired = null;
        clearSelection();
        var old = retire();
        route.localAuthorityRevoked();
        publish(Stage.DENIED);
        return new Transition<>(authority, old);
    }

    private void clearSelection() { selection = null; binding = null; }

    @Override public void close() { finishRetirement(closeOwner()); }

    private synchronized Attempt closeOwner() {
        if (closed) return null;
        closed = true;
        if (events != null) events.close();
        paired = null;
        authority = null;
        authorityOrigin = null;
        authorityPin = null;
        authorityInstance = null;
        clearSelection();
        return retire();
    }

    private Attempt retire() {
        Attempt old = current;
        current = null;
        // Drop any queued protected projection before teardown/settlement can block.
        if (old != null) publish(Stage.IDLE);
        route.suspend();
        if (old != null) old.watch.fence();
        return old;
    }

    private static void finishRetirement(Attempt old) {
        if (old == null) return;
        old.watch.shutdown();
        old.ready.completeExceptionally(new IOException("Direct session retired"));
        old.libraryReady.completeExceptionally(new IOException("Direct session retired"));
    }

    private final class Attempt implements SessionWatch.Consumer {
        final ConnectionRoutePolicy.Lease lease;
        final String selected;
        final Binding network;
        final WatchSocket socket = new WatchSocket();
        final SessionWatch watch;
        final CompletableFuture<View> ready = new CompletableFuture<>();
        final CompletableFuture<LibraryView> libraryReady = new CompletableFuture<>();
        List<String> visible;
        SessionWatch.Detail detail;
        View view;
        LibraryView libraryView;
        volatile boolean browse;
        boolean unsupported;
        Attempt(ConnectionRoutePolicy.Lease lease, String selected, Binding network) {
            this.lease = lease;
            this.selected = selected;
            this.network = network;
            watch = new SessionWatch(socket, elapsed, libraryOnly ? null : this, commands, () -> current == this && network.valid());
        }

        @Override public String sessions(List<String> ids) {
            visible = ids;
            if (selected != null && ids.contains(selected)) return selected;
            detail = null;
            return null;
        }
        @Override public void detail(SessionWatch.Detail snapshot) { detail = snapshot; }
        @Override public void published() throws IOException {
            synchronized (DirectLocalSession.this) {
                if (current != this || !network.valid()) throw new IOException("Direct session retired");
                if (view == null) return;
                view = new View(visible, detail, browse);
                if (socket.isOpen()) publish(Stage.LIVE);
            }
            kick();
        }

        @Override public void commandSettled() {
            synchronized (DirectLocalSession.this) {
                if (current != this) return;
                publish(stage);
            }
            kick();
        }
    }

    private void run(Attempt attempt, Binding binding, Paired paired) {
        var loss = ConnectionRoutePolicy.Loss.TRANSPORT;
        var terminal = Stage.UNAVAILABLE;
        java.util.concurrent.ScheduledFuture<?> setup = null;
        try {
            LocalOrigin origin = paired.origin();
            boolean echo = attempt.socket.open(binding, origin.host(),
                    origin.authority(), origin.port(), paired.pin(), paired.bearer(), true, !libraryOnly, () -> {
                        synchronized (this) {
                            route.probeCompleted(attempt.lease, ConnectionRoutePolicy.Probe.VERIFIED);
                            requirePhase(attempt, ConnectionRoutePolicy.Phase.CONNECT);
                        }
                    });
            synchronized (this) {
                route.connected(attempt.lease);
                requirePhase(attempt, ConnectionRoutePolicy.Phase.SNAPSHOT);
            }
            var deadline = attempt.socket.expireAfter(ConnectionRoutePolicy.SETUP_MS);
            setup = deadline;
            attempt.watch.libraryAvailability().thenAccept(available -> {
                synchronized (this) {
                    if (current != attempt || !attempt.network.valid() || !attempt.socket.isOpen()) return;
                    if (libraryOnly ? !available : attempt.visible == null) {
                        // Do not substitute another projection for the explicitly selected mode.
                        attempt.unsupported = true;
                        attempt.socket.close();
                        return;
                    }
                    route.snapshotReady(attempt.lease);
                    if (!route.ready(attempt.lease)) { attempt.socket.close(); return; }
                    deadline.cancel(false);
                    attempt.browse = available;
                    if (libraryOnly) attempt.libraryView = new LibraryView();
                    else attempt.view = new View(attempt.visible, attempt.detail, available);
                    publish(Stage.LIVE);
                }
                if (libraryOnly) attempt.libraryReady.complete(attempt.libraryView);
                else attempt.ready.complete(attempt.view);
                kick();
            });
            attempt.watch.run(echo, paired.instance(), ignored -> {});
        } catch (SSLException failure) {
            loss = ConnectionRoutePolicy.Loss.DENIED;
        } catch (WatchSocket.Rejected failure) {
            if (failure.status == 401 || failure.status == 403) loss = ConnectionRoutePolicy.Loss.DENIED;
        } catch (SessionWatch.End failure) {
            if (failure.code.equals("forbidden") || failure.code.equals("instance_changed"))
                loss = ConnectionRoutePolicy.Loss.DENIED;
            if (failure.code.equals("capability_unsupported")) terminal = Stage.UNSUPPORTED;
        } catch (IOException | java.security.GeneralSecurityException ignored) {
            // No exception text or credentials escape the transport owner.
        } finally {
            if (setup != null) setup.cancel(false);
            attempt.socket.close();
            attempt.watch.shutdown();
            boolean owned;
            synchronized (this) {
                owned = current == attempt;
                if (owned) {
                    route.failed(attempt.lease, loss);
                    current = null;
                    publish(!attempt.network.valid() ? Stage.UNAVAILABLE : loss == ConnectionRoutePolicy.Loss.DENIED ? Stage.DENIED :
                            attempt.unsupported ? Stage.UNSUPPORTED : terminal);
                }
            }
            if (owned) {
                attempt.ready.completeExceptionally(new IOException("Direct session unavailable"));
                attempt.libraryReady.completeExceptionally(new IOException("Direct session unavailable"));
            }
            kick();
        }
    }

    private void requirePhase(Attempt attempt, ConnectionRoutePolicy.Phase phase) throws IOException {
        var state = route.state();
        if (current != attempt || !attempt.network.valid() || state.lease() != attempt.lease || state.phase() != phase)
            throw new IOException("Direct session retired");
    }

    private synchronized Attempt live(View observed) {
        Attempt active = current;
        return active != null && observed != null && observed == active.view && active.watch.leaseLive() &&
                route.ready(active.lease) ? active : null;
    }

    private <T> CompletableFuture<T> browse(View observed, Function<LibraryBrowse, CompletableFuture<T>> request) {
        return browseAttempt(live(observed), request);
    }

    private synchronized Attempt liveLibrary(LibraryView observed) {
        Attempt active = current;
        return libraryOnly && active != null && observed != null && observed == active.libraryView &&
                active.watch.leaseLive() && route.ready(active.lease) ? active : null;
    }

    /** Presentation-lane fence: the terminal mailbox may not yet have drained. */
    boolean isLibraryLive(LibraryView observed) { return liveLibrary(observed) != null; }

    synchronized LibraryEvent libraryStatus() { return libraryOnly ? libraryEvent() : null; }

    private <T> CompletableFuture<T> browseAttempt(Attempt active, Function<LibraryBrowse, CompletableFuture<T>> request) {
        if (active == null || !active.browse) return unavailable();
        var library = active.watch.library();
        synchronized (library) {
            var pending = request.apply(library);
            long generation = library.generation();
            return pending.thenComposeAsync(result -> library.current(generation) && active.watch.leaseLive() ?
                    CompletableFuture.completedFuture(result) : unavailable());
        }
    }

    CompletableFuture<List<LibraryBrowse.Provider>> providers(View view) { return browse(view, LibraryBrowse::providers); }
    CompletableFuture<LibraryBrowse.Page> roots(View view, LibraryBrowse.Provider provider) { return browse(view, lib -> lib.roots(provider)); }
    CompletableFuture<LibraryBrowse.Page> children(View view, LibraryBrowse.Item item) { return browse(view, lib -> lib.children(item)); }
    CompletableFuture<LibraryBrowse.Page> more(View view) { return browse(view, LibraryBrowse::more); }
    CompletableFuture<LibraryBrowse.Page> refresh(View view) { return browse(view, LibraryBrowse::refresh); }
    CompletableFuture<LibraryBrowse.Page> back(View view) { return browse(view, LibraryBrowse::back); }
    CompletableFuture<LibraryBrowse.AudioDetail> detail(View view, LibraryBrowse.Item item) { return browse(view, lib -> lib.detail(item)); }

    CompletableFuture<List<LibraryBrowse.Provider>> libraryProviders(LibraryView view) { return browseAttempt(liveLibrary(view), LibraryBrowse::providers); }
    CompletableFuture<LibraryBrowse.Page> libraryRoots(LibraryView view, LibraryBrowse.Provider provider) { return browseAttempt(liveLibrary(view), lib -> lib.roots(provider)); }
    CompletableFuture<LibraryBrowse.Page> libraryChildren(LibraryView view, LibraryBrowse.Item item) { return browseAttempt(liveLibrary(view), lib -> lib.children(item)); }
    CompletableFuture<LibraryBrowse.Page> libraryMore(LibraryView view) { return browseAttempt(liveLibrary(view), LibraryBrowse::more); }
    CompletableFuture<LibraryBrowse.Page> libraryRefresh(LibraryView view) { return browseAttempt(liveLibrary(view), LibraryBrowse::refresh); }
    CompletableFuture<LibraryBrowse.Page> libraryBack(LibraryView view) { return browseAttempt(liveLibrary(view), LibraryBrowse::back); }
    CompletableFuture<LibraryBrowse.AudioDetail> libraryDetail(LibraryView view, LibraryBrowse.Item item) { return browseAttempt(liveLibrary(view), lib -> lib.detail(item)); }

    CompletableFuture<QueueCommand.Outcome> edit(View observed, String entry, String before, boolean remove) {
        Attempt active = live(observed);
        if (active == null) return CompletableFuture.completedFuture(QueueCommand.UNSENT);
        var result = active.watch.edit(observed.detail(), entry, before, remove);
        publishWrites(active);
        return result.thenApplyAsync(outcome -> outcome);
    }

    boolean acknowledgeUncertainty(View observed) {
        Attempt active = live(observed);
        if (active == null || !active.watch.acknowledgeUncertainty()) return false;
        publishWrites(active);
        return true;
    }

    private void publishWrites(Attempt active) {
        synchronized (this) {
            if (current != active) return;
            publish(stage);
        }
        kick();
    }

    private static <T> CompletableFuture<T> unavailable() {
        return CompletableFuture.failedFuture(new IOException("Direct session unavailable"));
    }
}
