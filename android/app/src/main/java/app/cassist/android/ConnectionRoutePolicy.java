package app.cassist.android;

import java.util.Objects;
import java.util.concurrent.ThreadLocalRandom;
import java.util.function.IntUnaryOperator;
import java.util.function.LongSupplier;

/** Thread-confined, per selected engine. The adapter owns WSS, trust, and all payloads. */
final class ConnectionRoutePolicy {
    static final int PROBE_MS = 3_000;
    static final int SETUP_MS = 5_000;
    static final int WRITE_MS = 5_000;
    private static final int RETRY_MS = 2_000;
    private static final int REMOTE_RECHECK_MS = 20_000;

    enum Network { LOCAL_POSSIBLE, VERIFIED_OFF_NETWORK, UNKNOWN }
    enum Route { LOCAL, REMOTE }
    enum Phase { SUSPENDED, PROBE, CONNECT, SNAPSHOT, READY, RETRY, BLOCKED }
    enum Probe { VERIFIED, ABSENT, INCONCLUSIVE, DENIED }
    enum Loss { TRANSPORT, DENIED, REVOKED }
    enum WriteResult { COMMITTED, NOT_COMMITTED, UNKNOWN }

    // Identity tokens: neither constructible outside the policy nor transferable across routes.
    static final class Lease {
        final Route route;
        private Lease(Route route) { this.route = route; }
    }
    static final class Write {
        final Lease lease;
        private Write(Lease lease) { this.lease = lease; }
    }
    record State(Phase phase, Lease lease, Lease localReprobe, long wakeAtMs, boolean writeUncertain,
                 boolean reconciliationNeeded) {}

    private final LongSupplier clock;
    private final IntUnaryOperator jitter;
    private Network network = Network.UNKNOWN;
    private Phase phase = Phase.SUSPENDED;
    private Lease lease;
    private Lease localReprobe;
    // Next local recheck when idle, or the current recheck's completion deadline.
    private long recheckAt = Long.MAX_VALUE;
    private long discoveryNotBefore;
    private long deadline = Long.MAX_VALUE;
    private long lastTime = -1;
    private long remoteExpires = -1;
    private boolean remoteRejected;
    private boolean localBlocked;
    private boolean uncertain;
    private boolean reconciled;
    private int retryStep;
    private long writeDeadline = Long.MAX_VALUE;
    private Write pending;

    ConnectionRoutePolicy(LongSupplier elapsedMillis) {
        this(elapsedMillis, bound -> ThreadLocalRandom.current().nextInt(bound));
    }

    ConnectionRoutePolicy(LongSupplier elapsedMillis, IntUnaryOperator jitter) {
        this.clock = Objects.requireNonNull(elapsedMillis);
        this.jitter = Objects.requireNonNull(jitter);
    }

    /** Changed binding or classification, or resume after suspend. The owner filters duplicate
     * unchanged network callbacks; two different bindings can have the same classification. */
    void networkChanged(Network next) {
        long now = now();
        network = Objects.requireNonNull(next);
        retryStep = 0;
        startProbe(now);
    }

    void suspend() { enter(Phase.SUSPENDED, null, Long.MAX_VALUE); }

    /** An unverified hint may request one local recheck, but cannot shorten a retry backoff. */
    void discoveryChanged() {
        long now = advance();
        if (remoteReady() && localReprobe == null) {
            if (now >= discoveryNotBefore) startReprobe(now);
            else recheckAt = Math.min(recheckAt, discoveryNotBefore);
        }
    }

    /** Deadline for independent, selected-engine remote authority, on this monotonic timebase.
     * Pass an expired deadline to withdraw it. Replacing authority fences a live remote lease. */
    void remoteAuthorityChanged(long expiresAtMs) {
        long now = now();
        remoteExpires = expiresAtMs;
        remoteRejected = false;
        if (lease != null && lease.route == Route.REMOTE) startProbe(now);
    }

    /** Only after explicit trusted repair/re-pair, never from discovery, timers or network change. */
    void localTrustRestored() {
        long now = now();
        localBlocked = false;
        if (phase == Phase.BLOCKED) startProbe(now);
    }

    /** Independently authenticated administrative revocation, even without a live socket. */
    void localAuthorityRevoked() {
        if (phase == Phase.SUSPENDED) localBlocked = true;
        else blockLocal();
    }

    State state() {
        advance();
        return new State(phase, lease, localReprobe, Math.min(recheckAt, Math.min(deadline, writeDeadline)), uncertain,
                uncertain && !reconciled);
    }

    /** VERIFIED means the *same* credential-free probe socket passed exact engine origin,
     * network binding and TLS SAN/SPKI checks. ABSENT needs positive transport-absence evidence. */
    void probeCompleted(Lease attempt, Probe result) {
        long now = advance();
        if (attempt != null && attempt == localReprobe) {
            switch (result) {
                case VERIFIED -> enter(Phase.CONNECT, attempt, after(now, SETUP_MS));
                case DENIED -> blockLocal();
                case ABSENT, INCONCLUSIVE -> completeReprobe(now);
            }
            return;
        }
        if (!current(attempt, Phase.PROBE)) return;
        switch (result) {
            case VERIFIED -> transition(Phase.CONNECT, after(now, SETUP_MS));
            case DENIED -> blockLocal();
            case ABSENT -> {
                if (network == Network.VERIFIED_OFF_NETWORK && remoteAvailable(now)) {
                    enter(Phase.CONNECT, new Lease(Route.REMOTE), untilRemote(now, SETUP_MS));
                } else retry(now);
            }
            case INCONCLUSIVE -> retry(now);
        }
    }

    /** WSS upgrade authenticated with route-specific authority and exact engine/protocol binding. */
    void connected(Lease attempt) {
        long now = advance();
        if (current(attempt, Phase.CONNECT)) transition(Phase.SNAPSHOT, until(now, SETUP_MS));
    }

    /** Fresh authorized instance/session snapshot on this lease, not carried from another socket. */
    void snapshotReady(Lease attempt) {
        long now = advance();
        if (!current(attempt, Phase.SNAPSHOT)) return;
        retryStep = 0;
        if (uncertain) reconciled = true;
        transition(Phase.READY, lease.route == Route.LOCAL ? Long.MAX_VALUE : remoteExpires);
        if (remoteReady()) scheduleReprobe(now);
    }

    void failed(Lease attempt, Loss reason) {
        long now = now();
        if (attempt != null && attempt == localReprobe) {
            probeCompleted(attempt, reason == Loss.TRANSPORT ? Probe.INCONCLUSIVE : Probe.DENIED);
            return;
        }
        if (lease == null || attempt != lease) return;
        Objects.requireNonNull(reason);
        if (reason != Loss.TRANSPORT && lease.route == Route.LOCAL) blockLocal();
        else if (reason != Loss.TRANSPORT) {
            remoteRejected = true;
            startProbe(now);
        } else retry(now);
    }

    boolean ready(Lease attempt) {
        advance();
        return current(attempt, Phase.READY);
    }

    /** Caller must send, at most once, inline with acquiring this permit on the owner thread.
     * No queued command/retry facility. Any send exception counts as UNKNOWN unless proven otherwise. */
    Write beginWrite(Lease attempt) {
        long now = advance();
        if (!current(attempt, Phase.READY) || uncertain || pending != null) return null;
        pending = new Write(lease);
        writeDeadline = after(now, WRITE_MS);
        return pending;
    }

    /** Return true only for a still-current, authoritative result. A receipt is not presentation. */
    boolean writeFinished(Write write, WriteResult result) {
        long now = advance();
        if (pending == null || write != pending) return false;
        Objects.requireNonNull(result);
        if (result == WriteResult.UNKNOWN) {
            startProbe(now);
            return false;
        }
        pending = null;
        writeDeadline = Long.MAX_VALUE;
        return true;
    }

    /** Acknowledges uncertainty after reconciliation, not success and not permission to replay. */
    boolean acknowledgeUncertainty(Lease attempt) {
        advance();
        if (!current(attempt, Phase.READY) || !uncertain || !reconciled) return false;
        uncertain = false;
        reconciled = false;
        return true;
    }

    private boolean current(Lease attempt, Phase expected) {
        return attempt != null && attempt == lease && phase == expected;
    }

    private long advance() {
        long now = now();
        if (pending != null && now >= writeDeadline) startProbe(now);
        else if (deadline != Long.MAX_VALUE && now >= deadline) {
            switch (phase) {
                case RETRY, READY -> startProbe(now);
                case PROBE, CONNECT, SNAPSHOT -> retry(now);
                default -> throw new AssertionError(phase);
            }
        } else if (remoteReady() && now >= recheckAt) {
            if (localReprobe == null) startReprobe(now);
            else completeReprobe(now);
        }
        return now;
    }

    private boolean remoteReady() { return phase == Phase.READY && lease.route == Route.REMOTE; }

    private void startReprobe(long now) {
        localReprobe = new Lease(Route.LOCAL);
        recheckAt = after(now, PROBE_MS);
    }

    private void scheduleReprobe(long now) {
        localReprobe = null;
        recheckAt = after(now, REMOTE_RECHECK_MS + spread(5_000));
    }

    private void completeReprobe(long now) {
        discoveryNotBefore = after(now, REMOTE_RECHECK_MS);
        scheduleReprobe(now);
    }

    private void startProbe(long now) {
        if (localBlocked) enter(Phase.BLOCKED, null, Long.MAX_VALUE);
        else enter(Phase.PROBE, new Lease(Route.LOCAL), after(now, PROBE_MS));
    }

    private void blockLocal() {
        localBlocked = true;
        enter(Phase.BLOCKED, null, Long.MAX_VALUE);
    }

    private void retry(long now) {
        int base = RETRY_MS << retryStep;
        retryStep = Math.min(4, retryStep + 1);
        enter(Phase.RETRY, null, after(now, base + spread(base / 2)));
    }

    private void enter(Phase next, Lease nextLease, long wakeAt) {
        if (pending != null) uncertain = true;
        pending = null;
        writeDeadline = Long.MAX_VALUE;
        reconciled = false;
        localReprobe = null;
        recheckAt = Long.MAX_VALUE;
        discoveryNotBefore = 0;
        lease = nextLease;
        transition(next, wakeAt);
    }

    private void transition(Phase next, long wakeAt) { phase = next; deadline = wakeAt; }

    private int spread(int bound) { return Math.floorMod(jitter.applyAsInt(bound), bound); }

    private boolean remoteAvailable(long now) { return !remoteRejected && now < remoteExpires; }

    private long until(long now, int delay) {
        return lease.route == Route.LOCAL ? after(now, delay) : untilRemote(now, delay);
    }

    private long untilRemote(long now, int delay) { return Math.min(remoteExpires, after(now, delay)); }

    private static long after(long now, int delay) { return Math.min(now, Long.MAX_VALUE - 1 - delay) + delay; }

    private long now() {
        long next = clock.getAsLong();
        if (next < 0 || next < lastTime || next >= Long.MAX_VALUE - 1) {
            throw new IllegalStateException("Invalid monotonic time");
        }
        return lastTime = next;
    }
}
