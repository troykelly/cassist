package app.cassist.android;

import java.io.IOException;
import java.net.InetAddress;
import java.net.URI;
import java.util.List;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import java.util.function.Function;
import java.util.function.LongSupplier;
import javax.net.SocketFactory;
import javax.net.ssl.SSLException;

/** Owns one selected engine's direct application session. No remote transport or implicit retry. */
final class DirectLocalSession implements AutoCloseable {
    // The platform supplies the selected LAN binding and independently paired origin and pin.
    // Discovery cannot provide authority, nor may the adapter substitute a fallback socket factory.
    record Binding(SocketFactory network, InetAddress address, URI origin, String pin) {
        Binding {
            Objects.requireNonNull(network);
            Objects.requireNonNull(address);
            Objects.requireNonNull(origin);
            Objects.requireNonNull(pin);
            String host = origin.getHost();
            if (!"https".equals(origin.getScheme()) || host == null || origin.getRawUserInfo() != null ||
                    origin.getRawQuery() != null || origin.getRawFragment() != null || !origin.getRawPath().isEmpty() ||
                    origin.getPort() < 1 || origin.getPort() > 65535 ||
                    !origin.getRawAuthority().equals(host + ":" + origin.getPort()) ||
                    !host.matches("[A-Za-z0-9.-]+|\\[[0-9a-fA-F:.]+\\]") ||
                    address.isAnyLocalAddress() || address.isMulticastAddress())
                throw new IllegalArgumentException("Invalid paired LAN binding");
        }
    }

    record View(List<String> sessions, SessionWatch.Detail detail, boolean browse) {}
    private final ConnectionRoutePolicy route;
    private final LongSupplier elapsed;
    private final QueueCommand.Guard commands = new QueueCommand.Guard();
    private volatile Attempt current;
    private boolean closed;
    private URI pairedOrigin;
    private String pairedPin, pairedInstance;

    DirectLocalSession(LongSupplier elapsed) {
        this.elapsed = Objects.requireNonNull(elapsed);
        route = new ConnectionRoutePolicy(elapsed);
    }

    /** Explicit connection or rebind. The previous attempt is fenced and physically closed first.
     * Only a trusted adapter may set repaired after an explicit pairing/authority decision. */
    synchronized CompletableFuture<View> connect(Binding binding, String bearer, String expectedInstance,
                                                  String selectedSession, boolean repaired) {
        Objects.requireNonNull(binding);
        Objects.requireNonNull(bearer);
        Objects.requireNonNull(expectedInstance);
        if (closed) return unavailable();
        retire();
        if (pairedOrigin == null) {
            pairedOrigin = binding.origin();
            pairedPin = binding.pin();
            pairedInstance = expectedInstance;
        } else if (!pairedOrigin.equals(binding.origin()) || !pairedInstance.equals(expectedInstance) ||
                (!pairedPin.equals(binding.pin()) && (!repaired || commands.uncertain()))) {
            return unavailable();
        } else {
            pairedPin = binding.pin();
        }
        if (repaired) route.localTrustRestored();
        route.networkChanged(ConnectionRoutePolicy.Network.LOCAL_POSSIBLE);
        var state = route.state();
        if (state.phase() != ConnectionRoutePolicy.Phase.PROBE || state.lease().route != ConnectionRoutePolicy.Route.LOCAL)
            return unavailable();
        var attempt = new Attempt(state.lease(), selectedSession);
        current = attempt;
        var reader = new Thread(() -> run(attempt, binding, bearer, expectedInstance), "Cassist direct connection");
        reader.setDaemon(true);
        reader.start();
        return attempt.ready.handleAsync((initial, failure) -> {
            if (failure != null || current != attempt || !attempt.socket.isOpen())
                throw new java.util.concurrent.CompletionException(new IOException("Direct session unavailable"));
            return initial;
        });
    }

    synchronized View view() { return current == null || !current.socket.isOpen() ? null : current.view; }

    Long observedSeconds(View observed) {
        return live(observed) != null && observed.detail() != null && elapsed.getAsLong() < observed.detail().observedUntil()
                ? observed.detail().seconds() : null;
    }

    synchronized void suspend() { retire(); }

    synchronized void revoke() {
        retire();
        route.localAuthorityRevoked();
    }

    @Override public synchronized void close() {
        closed = true;
        retire();
    }

    private void retire() {
        Attempt old = current;
        current = null;
        route.suspend();
        if (old != null) {
            old.socket.close();
            old.watch.shutdown();
            old.ready.completeExceptionally(new IOException("Direct session retired"));
        }
    }

    private final class Attempt implements SessionWatch.Consumer {
        final ConnectionRoutePolicy.Lease lease;
        final String selected;
        final WatchSocket socket = new WatchSocket();
        final SessionWatch watch = new SessionWatch(socket, elapsed, this, commands, () -> current == this);
        final CompletableFuture<View> ready = new CompletableFuture<>();
        List<String> visible;
        SessionWatch.Detail detail;
        View view;
        volatile boolean browse;
        Attempt(ConnectionRoutePolicy.Lease lease, String selected) { this.lease = lease; this.selected = selected; }

        @Override public String sessions(List<String> ids) {
            visible = ids;
            if (selected != null && ids.contains(selected)) return selected;
            detail = null;
            return null;
        }
        @Override public void detail(SessionWatch.Detail snapshot) { detail = snapshot; }
        @Override public void published() throws IOException {
            synchronized (DirectLocalSession.this) {
                if (current != this) throw new IOException("Direct session retired");
                if (view != null) view = new View(visible, detail, browse);
            }
        }
    }

    private void run(Attempt attempt, Binding binding, String bearer, String expectedInstance) {
        var loss = ConnectionRoutePolicy.Loss.TRANSPORT;
        java.util.concurrent.ScheduledFuture<?> setup = null;
        try {
            URI origin = binding.origin();
            boolean echo = attempt.socket.open(binding.network(), binding.address(), origin.getHost(),
                    origin.getRawAuthority(), origin.getPort(), binding.pin(), bearer, true, () -> {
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
                    if (current != attempt || !attempt.socket.isOpen() || attempt.visible == null) return;
                    route.snapshotReady(attempt.lease);
                    if (!route.ready(attempt.lease)) { attempt.socket.close(); return; }
                    deadline.cancel(false);
                    attempt.browse = available;
                    attempt.view = new View(attempt.visible, attempt.detail, available);
                    attempt.ready.complete(attempt.view);
                }
            });
            attempt.watch.run(echo, expectedInstance, ignored -> {});
        } catch (SSLException failure) {
            loss = ConnectionRoutePolicy.Loss.DENIED;
        } catch (WatchSocket.Rejected failure) {
            if (failure.status == 401 || failure.status == 403) loss = ConnectionRoutePolicy.Loss.DENIED;
        } catch (SessionWatch.End failure) {
            if (failure.code.equals("forbidden") || failure.code.equals("instance_changed"))
                loss = ConnectionRoutePolicy.Loss.DENIED;
        } catch (IOException | java.security.GeneralSecurityException ignored) {
            // No exception text or credentials escape the transport owner.
        } finally {
            if (setup != null) setup.cancel(false);
            attempt.socket.close();
            attempt.watch.shutdown();
            synchronized (this) {
                if (current == attempt) {
                    route.failed(attempt.lease, loss);
                    current = null;
                    attempt.ready.completeExceptionally(new IOException("Direct session unavailable"));
                }
            }
        }
    }

    private void requirePhase(Attempt attempt, ConnectionRoutePolicy.Phase phase) throws IOException {
        var state = route.state();
        if (current != attempt || state.lease() != attempt.lease || state.phase() != phase)
            throw new IOException("Direct session retired");
    }

    private synchronized Attempt live(View observed) {
        Attempt active = current;
        return active != null && observed != null && observed == active.view && active.socket.isOpen() &&
                route.ready(active.lease) ? active : null;
    }

    private <T> CompletableFuture<T> browse(View observed, Function<LibraryBrowse, CompletableFuture<T>> request) {
        Attempt active = live(observed);
        if (active == null || !active.browse) return unavailable();
        return request.apply(active.watch.library()).thenComposeAsync(result -> current == active && active.socket.isOpen() ?
                CompletableFuture.completedFuture(result) : unavailable());
    }

    CompletableFuture<List<LibraryBrowse.Provider>> providers(View view) { return browse(view, LibraryBrowse::providers); }
    CompletableFuture<LibraryBrowse.Page> roots(View view, LibraryBrowse.Provider provider) { return browse(view, lib -> lib.roots(provider)); }
    CompletableFuture<LibraryBrowse.Page> children(View view, LibraryBrowse.Item item) { return browse(view, lib -> lib.children(item)); }
    CompletableFuture<LibraryBrowse.Page> more(View view) { return browse(view, LibraryBrowse::more); }
    CompletableFuture<LibraryBrowse.Page> back(View view) { return browse(view, LibraryBrowse::back); }
    CompletableFuture<LibraryBrowse.AudioDetail> detail(View view, LibraryBrowse.Item item) { return browse(view, lib -> lib.detail(item)); }

    CompletableFuture<QueueCommand.Outcome> edit(View observed, String entry, String before, boolean remove) {
        Attempt active = live(observed);
        return active == null ? CompletableFuture.completedFuture(QueueCommand.UNSENT) :
                active.watch.edit(observed.detail(), entry, before, remove).thenApplyAsync(result -> result);
    }

    boolean acknowledgeUncertainty(View observed) {
        Attempt active = live(observed);
        return active != null && active.watch.acknowledgeUncertainty();
    }

    private static <T> CompletableFuture<T> unavailable() {
        return CompletableFuture.failedFuture(new IOException("Direct session unavailable"));
    }
}
