package app.cassist.android;

import static app.cassist.android.ConnectionRoutePolicy.*;

public final class ConnectionRoutePolicyTest {
    private long now;
    private final ConnectionRoutePolicy policy = new ConnectionRoutePolicy(() -> now, bound -> bound - 1);

    public static void main(String[] args) {
        new ConnectionRoutePolicyTest().localWins();
        new ConnectionRoutePolicyTest().remoteChecks();
        new ConnectionRoutePolicyTest().healthyRemoteSurvivesReprobes();
        new ConnectionRoutePolicyTest().discoveryStormIsBounded();
        new ConnectionRoutePolicyTest().reprobeDenialFencesRemote();
        new ConnectionRoutePolicyTest().deniedNeverFallsBack();
        new ConnectionRoutePolicyTest().networkSwitchAndUncertainWrite();
        new ConnectionRoutePolicyTest().timeoutsAndLoss();
        new ConnectionRoutePolicyTest().remoteRevocation();
        System.out.println("Android local-first route policy checks passed");
    }

    private void localWins() {
        policy.remoteAuthorityChanged(60_000);
        policy.networkChanged(Network.VERIFIED_OFF_NETWORK);
        Lease local = state(Phase.PROBE, Route.LOCAL).lease();
        policy.connected(local); // The upgrade cannot skip verification.
        state(Phase.PROBE, Route.LOCAL);
        policy.probeCompleted(local, Probe.VERIFIED);
        finish(local);
        policy.remoteAuthorityChanged(-1);
        policy.discoveryChanged();
        check(policy.ready(local));
        policy.suspend();
        state(Phase.SUSPENDED, null);
        check(!policy.ready(local));
        policy.networkChanged(Network.LOCAL_POSSIBLE);
        Lease offlineLocal = state(Phase.PROBE, Route.LOCAL).lease();
        policy.probeCompleted(offlineLocal, Probe.VERIFIED);
        finish(offlineLocal);
    }

    private void remoteChecks() {
        policy.remoteAuthorityChanged(60_000);
        for (Network network : new Network[]{ Network.LOCAL_POSSIBLE, Network.UNKNOWN }) {
            policy.networkChanged(network);
            policy.probeCompleted(state(Phase.PROBE, Route.LOCAL).lease(), Probe.ABSENT);
            state(Phase.RETRY, null);
        }
        policy.networkChanged(Network.VERIFIED_OFF_NETWORK);
        policy.probeCompleted(state(Phase.PROBE, Route.LOCAL).lease(), Probe.INCONCLUSIVE);
        state(Phase.RETRY, null);
        Lease remote = remoteReady();
        now = state(Phase.READY, Route.REMOTE).wakeAtMs() - 1;
        check(policy.ready(remote));
        now++;
        check(policy.ready(remote));
        Lease local = state(Phase.READY, Route.REMOTE).localReprobe();
        check(local != null);
        policy.probeCompleted(local, Probe.VERIFIED);
        check(!policy.ready(remote));
        check(state(Phase.CONNECT, Route.LOCAL).lease() == local);
        finish(local);
        policy.failed(remote, Loss.REVOKED);
        check(policy.ready(local));
    }

    private void healthyRemoteSurvivesReprobes() {
        long expiry = 1_200_000;
        policy.remoteAuthorityChanged(expiry);
        Lease remote = remoteReady(); // The only upgrade and initial snapshot.
        for (int i = 0; i < 24; i++) {
            if (i % 4 == 0) policy.discoveryChanged();
            if (state(Phase.READY, Route.REMOTE).localReprobe() == null) {
                now = state(Phase.READY, Route.REMOTE).wakeAtMs();
            }
            State probing = state(Phase.READY, Route.REMOTE);
            Lease probe = probing.localReprobe();
            check(probing.lease() == remote && probe != null && probe.route == Route.LOCAL);
            policy.discoveryChanged();
            check(state(Phase.READY, Route.REMOTE).localReprobe() == probe);
            policy.connected(probe); // Verification alone is the only promotion path.
            policy.snapshotReady(probe);
            check(!policy.ready(probe) && policy.beginWrite(probe) == null);
            if (i % 4 == 2) {
                now = probing.wakeAtMs(); // Timeout must not promote a late result.
                policy.probeCompleted(probe, Probe.VERIFIED);
            } else policy.probeCompleted(probe, i % 4 == 1 ? Probe.INCONCLUSIVE : Probe.ABSENT);
            State same = state(Phase.READY, Route.REMOTE);
            check(same.lease() == remote && same.localReprobe() == null && !same.writeUncertain());
        }
        policy.discoveryChanged();
        now = state(Phase.READY, Route.REMOTE).wakeAtMs();
        Lease last = state(Phase.READY, Route.REMOTE).localReprobe();
        check(last != null);
        now = expiry;
        policy.probeCompleted(last, Probe.VERIFIED);
        check(!policy.ready(remote));
        State fresh = state(Phase.PROBE, Route.LOCAL);
        check(fresh.localReprobe() == null && fresh.lease() != last);
        policy.probeCompleted(fresh.lease(), Probe.ABSENT);
        state(Phase.RETRY, null); // Reprobes cannot extend remote authority.
    }

    private void discoveryStormIsBounded() {
        policy.remoteAuthorityChanged(120_000);
        Lease remote = remoteReady();
        policy.discoveryChanged();
        Lease first = state(Phase.READY, Route.REMOTE).localReprobe();
        check(first != null);
        policy.probeCompleted(first, Probe.ABSENT);
        for (now = 0; now < 20_000; now += 10) {
            policy.discoveryChanged();
            State same = state(Phase.READY, Route.REMOTE);
            check(same.localReprobe() == null && same.lease() == remote && same.wakeAtMs() == 20_000);
        }
        Lease next = state(Phase.READY, Route.REMOTE).localReprobe();
        check(next != null && next != first);
        policy.probeCompleted(first, Probe.VERIFIED);
        check(policy.ready(remote));
        policy.probeCompleted(next, Probe.VERIFIED);
        check(state(Phase.CONNECT, Route.LOCAL).lease() == next && !policy.ready(remote));

        policy.failed(next, Loss.TRANSPORT);
        for (int i = 0; i < 6; i++) {
            long deadline = state(Phase.RETRY, null).wakeAtMs();
            for (; now < deadline; now += Math.min(10, deadline - now)) {
                policy.discoveryChanged();
                check(state(Phase.RETRY, null).wakeAtMs() == deadline);
            }
            policy.discoveryChanged();
            Lease attempt = state(Phase.PROBE, Route.LOCAL).lease();
            policy.probeCompleted(attempt, Probe.INCONCLUSIVE);
        }
        policy.networkChanged(Network.LOCAL_POSSIBLE);
        state(Phase.PROBE, Route.LOCAL); // Real binding changes do not wait for retry.
    }

    private void reprobeDenialFencesRemote() {
        policy.remoteAuthorityChanged(60_000);
        Lease remote = remoteReady();
        Write write = policy.beginWrite(remote);
        policy.discoveryChanged();
        Lease probe = state(Phase.READY, Route.REMOTE).localReprobe();
        check(write != null && probe != null && policy.ready(remote));
        policy.probeCompleted(probe, Probe.ABSENT);
        check(policy.writeFinished(write, WriteResult.COMMITTED));
        policy.discoveryChanged();
        now = state(Phase.READY, Route.REMOTE).wakeAtMs();
        Write next = policy.beginWrite(remote);
        check(next != null);
        policy.discoveryChanged();
        policy.probeCompleted(state(Phase.READY, Route.REMOTE).localReprobe(), Probe.DENIED);
        check(!policy.ready(remote) && !policy.writeFinished(next, WriteResult.COMMITTED));
        check(state(Phase.BLOCKED, null).reconciliationNeeded());
    }

    private void deniedNeverFallsBack() {
        policy.remoteAuthorityChanged(60_000);
        policy.networkChanged(Network.VERIFIED_OFF_NETWORK);
        policy.probeCompleted(state(Phase.PROBE, Route.LOCAL).lease(), Probe.DENIED);
        state(Phase.BLOCKED, null);
        policy.networkChanged(Network.VERIFIED_OFF_NETWORK);
        policy.discoveryChanged();
        state(Phase.BLOCKED, null);
        policy.localTrustRestored();
        Lease local = state(Phase.PROBE, Route.LOCAL).lease();
        policy.probeCompleted(local, Probe.VERIFIED);
        finish(local);
        policy.failed(local, Loss.DENIED);
        state(Phase.BLOCKED, null);
        policy.localTrustRestored();
        local = state(Phase.PROBE, Route.LOCAL).lease();
        policy.probeCompleted(local, Probe.VERIFIED);
        policy.failed(local, Loss.REVOKED);
        state(Phase.BLOCKED, null);
        policy.suspend();
        policy.localAuthorityRevoked();
        state(Phase.SUSPENDED, null);
        policy.networkChanged(Network.VERIFIED_OFF_NETWORK);
        state(Phase.BLOCKED, null);
    }

    private void networkSwitchAndUncertainWrite() {
        policy.remoteAuthorityChanged(60_000);
        Lease remote = remoteReady();
        Write write = policy.beginWrite(remote);
        check(write != null && policy.beginWrite(remote) == null);
        policy.networkChanged(Network.LOCAL_POSSIBLE);
        check(!policy.ready(remote));
        check(!policy.writeFinished(write, WriteResult.COMMITTED));
        State probe = state(Phase.PROBE, Route.LOCAL);
        check(probe.writeUncertain() && probe.reconciliationNeeded());
        policy.snapshotReady(remote);
        state(Phase.PROBE, Route.LOCAL);
        check(!policy.acknowledgeUncertainty(probe.lease()));
        policy.probeCompleted(probe.lease(), Probe.VERIFIED);
        finish(probe.lease());
        State fresh = state(Phase.READY, Route.LOCAL);
        check(fresh.writeUncertain() && !fresh.reconciliationNeeded());
        check(policy.beginWrite(fresh.lease()) == null);
        check(policy.acknowledgeUncertainty(fresh.lease()));
        Write next = policy.beginWrite(fresh.lease());
        check(next != null && write != next);
        check(!policy.writeFinished(write, WriteResult.NOT_COMMITTED));
        check(policy.writeFinished(next, WriteResult.NOT_COMMITTED));
        check(!policy.writeFinished(next, WriteResult.COMMITTED));
    }

    private void timeoutsAndLoss() {
        policy.remoteAuthorityChanged(60_000);
        policy.networkChanged(Network.VERIFIED_OFF_NETWORK);
        State probe = state(Phase.PROBE, Route.LOCAL);
        now = probe.wakeAtMs();
        policy.probeCompleted(probe.lease(), Probe.ABSENT);
        now = state(Phase.RETRY, null).wakeAtMs();
        Lease local = state(Phase.PROBE, Route.LOCAL).lease();
        policy.probeCompleted(local, Probe.VERIFIED);
        finish(local);
        Write write = policy.beginWrite(local);
        now += WRITE_MS;
        check(!policy.writeFinished(write, WriteResult.COMMITTED));
        State again = state(Phase.PROBE, Route.LOCAL);
        check(again.writeUncertain() && again.reconciliationNeeded());
        policy.failed(again.lease(), Loss.TRANSPORT);
        check(state(Phase.RETRY, null).reconciliationNeeded());
        for (int i = 0; i < 8; i++) {
            long delay = state(Phase.RETRY, null).wakeAtMs() - now;
            check(delay >= 2_000 && delay < 48_000);
            now += delay;
            policy.probeCompleted(state(Phase.PROBE, Route.LOCAL).lease(), Probe.INCONCLUSIVE);
        }
    }

    private void remoteRevocation() {
        policy.remoteAuthorityChanged(1_000);
        Lease remote = remoteReady();
        now = 1_000;
        check(!policy.ready(remote));
        policy.probeCompleted(state(Phase.PROBE, Route.LOCAL).lease(), Probe.ABSENT);
        state(Phase.RETRY, null);
        policy.remoteAuthorityChanged(60_000);
        remote = remoteReady();
        policy.failed(remote, Loss.REVOKED);
        policy.probeCompleted(state(Phase.PROBE, Route.LOCAL).lease(), Probe.ABSENT);
        state(Phase.RETRY, null);
        policy.remoteAuthorityChanged(70_000);
        remote = remoteReady();
        policy.remoteAuthorityChanged(-1);
        check(!policy.ready(remote));
        policy.probeCompleted(state(Phase.PROBE, Route.LOCAL).lease(), Probe.ABSENT);
        state(Phase.RETRY, null);
    }

    private Lease remoteReady() {
        policy.networkChanged(Network.VERIFIED_OFF_NETWORK);
        policy.probeCompleted(state(Phase.PROBE, Route.LOCAL).lease(), Probe.ABSENT);
        Lease remote = state(Phase.CONNECT, Route.REMOTE).lease();
        finish(remote);
        return remote;
    }

    private void finish(Lease lease) {
        check(!policy.ready(lease));
        policy.snapshotReady(lease); // No snapshot before an authenticated upgrade.
        check(!policy.ready(lease));
        policy.connected(lease);
        check(!policy.ready(lease));
        policy.snapshotReady(lease);
        check(policy.ready(lease));
    }

    private State state(Phase phase, Route route) {
        State state = policy.state();
        check(state.phase() == phase);
        check((state.lease() == null ? null : state.lease().route) == route);
        return state;
    }

    private static void check(boolean expected) {
        if (!expected) throw new AssertionError("Route invariant not satisfied");
    }
}
