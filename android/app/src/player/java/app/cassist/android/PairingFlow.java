package app.cassist.android;

import java.nio.charset.StandardCharsets;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import java.util.function.Consumer;
import java.util.function.LongSupplier;

/** Pairs with a player, once for each call. Call it on its lane; the results come there too. */
final class PairingFlow {
    enum Outcome {
        PAIRED,
        /** Paired, in place of an earlier pairing with this player. That one may still be in the player's list. */
        PAIRED_AGAIN,
        /** Nothing was sent. Another player is paired: remove that one first. */
        OTHER_PLAYER,
        /** Nothing was sent, and the same code can be used again. */
        NO_LOCAL_NETWORK, CANNOT_REACH, NOT_CONFIRMED, CANCELLED,
        /** This phone has sent this code before, so it was not sent again. A new code is needed. */
        SENT_BEFORE,
        /** The player refused the code. There is no new pairing. */
        CODE_REFUSED,
        /** The engine is too old for this app. The code was not used. */
        UPDATE_NEEDED,
        /** The code may have been used. A pairing that nobody knows of may be on the player. */
        UNCERTAIN,
        /** Nothing was sent, because the phone could not save. */
        NOT_SAVED,
        /** Nothing was sent. What is stored cannot be read now. It may be fine: try again later. */
        STORE_UNAVAILABLE,
        /** Nothing was sent. What is stored is damaged and has to be deleted first. */
        UNREADABLE
    }

    /** {@link HomeNetwork} in the app. The listener gets a network, or null when it is lost. */
    interface Networks {
        void start(LocalOrigin origin, Consumer<DirectLocalSession.Binding> listener);
        void stop();
    }

    private static final long[] SAVE_PAUSES_MS = {200, 1000, 3000};

    private final PairingFile file;
    private final Networks networks;
    private final Executor worker, lane, patience;
    private final LongSupplier wallSeconds;
    private Run run;

    /** <code>patience</code> runs its task on the lane when a network should have been found. */
    PairingFlow(PairingFile file, Networks networks, Executor worker, Executor lane, Executor patience, LongSupplier wallSeconds) {
        this.file = file;
        this.networks = networks;
        this.worker = worker;
        this.lane = lane;
        this.patience = patience;
        this.wallSeconds = wallSeconds;
    }

    private static final class Run {
        final CompletableFuture<Outcome> result = new CompletableFuture<>();
        boolean started;
        // Between the lane and the worker.
        private PairingClient client;
        private boolean cancelled;
        synchronized boolean use(PairingClient next) { client = next; return !cancelled; }
        synchronized boolean isCancelled() { return cancelled; }
        synchronized void cancel() { cancelled = true; if (client != null) client.close(); }
    }

    boolean running() { return run != null; }

    /** @param phone what other people may call this phone, or an empty text */
    CompletableFuture<Outcome> pair(PairingCode read, String phone) {
        if (run != null) throw new IllegalStateException("Already pairing");
        String introduction = introduction(phone);
        var next = new Run();
        run = next;
        Consumer<DirectLocalSession.Binding> listener = binding -> {
            if (run != next || next.started || binding == null) return;
            next.started = true;
            try {
                worker.execute(() -> {
                    Outcome outcome;
                    try { outcome = redeem(next, read, introduction, binding); }
                    catch (RuntimeException unexpected) { outcome = Outcome.CANNOT_REACH; } // Before the mark, so nothing was sent.
                    var result = outcome;
                    lane.execute(() -> end(next, result));
                });
            } catch (java.util.concurrent.RejectedExecutionException ending) { end(next, Outcome.CANNOT_REACH); }
        };
        try { networks.start(read.origin, listener); }
        catch (RuntimeException refused) { // Android has a limit for callbacks, and checks a permission.
            if (!next.started) end(next, Outcome.NO_LOCAL_NETWORK);
            return next.result;
        }
        patience.execute(() -> { if (run == next && !next.started) end(next, Outcome.NO_LOCAL_NETWORK); });
        return next.result;
    }

    /**
     * The run ends soon, with what is true then: CANCELLED if the code was not sent, or the answer of
     * the player if it was already there, also PAIRED. Without an answer it is UNCERTAIN.
     */
    void cancel() {
        if (run == null) return;
        run.cancel();
        if (!run.started) end(run, Outcome.CANCELLED);
    }

    private void end(Run ended, Outcome outcome) {
        if (run != ended) return;
        run = null;
        try { networks.stop(); }
        finally { ended.result.complete(outcome); }
    }

    /** At most 128 bytes, cut at a whole character. */
    private static String introduction(String phone) {
        String name = phone.strip();
        while (name.getBytes(StandardCharsets.UTF_8).length > 128) name = name.substring(0, name.offsetByCodePoints(name.length(), -1));
        return (name.isEmpty() ? "" : ",\"name\":" + RouterWire.json(name)) + ",\"claims\":\"app\"";
    }

    private Outcome redeem(Run run, PairingCode code, String introduction, DirectLocalSession.Binding binding) {
        var stored = file.load();
        if (stored.state() == PairingFile.State.UNAVAILABLE) return Outcome.STORE_UNAVAILABLE;
        if (stored.state() == PairingFile.State.UNREADABLE) return Outcome.UNREADABLE;
        if (stored.pairing() != null && !stored.pairing().pin().equals(code.pin)) return Outcome.OTHER_PLAYER;
        PairingClient client;
        try {
            code.origin.requireAddress(binding.address());
            client = new PairingClient(binding);
        } catch (IllegalArgumentException notLocal) { return Outcome.CANNOT_REACH; }
        // A leftover of an earlier attempt must not be forgotten by the end of this one.
        boolean leftover = stored.attemptOpen();
        try { file.beginAttempt(code.mark); }
        catch (PairingFile.Failed failed) {
            return switch (failed.reason) {
                case SENT_BEFORE -> Outcome.SENT_BEFORE;
                case UNAVAILABLE -> Outcome.STORE_UNAVAILABLE;
                case UNREADABLE -> Outcome.UNREADABLE;
                // Without this, a mark that was written all the same would block a code that was never sent.
                case NOT_SAVED -> unsent(code, leftover, Outcome.NOT_SAVED);
            };
        }
        try {
            var outcome = exchange(run, code, introduction, client, leftover);
            return outcome == Outcome.PAIRED && stored.pairing() != null ? Outcome.PAIRED_AGAIN : outcome;
        }
        catch (RuntimeException unexpected) {
            return client.sent() ? Outcome.UNCERTAIN : unsent(code, leftover, Outcome.CANNOT_REACH);
        }
    }

    private Outcome exchange(Run run, PairingCode code, String introduction, PairingClient client, boolean leftover) {
        PairingClient.Credential credential;
        try {
            if (!run.use(client)) return unsent(code, leftover, Outcome.CANCELLED);
            credential = client.redeemTrustedEnvelope(code.envelope, introduction);
        } catch (PairingClient.Failure failure) {
            if (!client.sent())
                return unsent(code, leftover, run.isCancelled() ? Outcome.CANCELLED : client.unproven() ? Outcome.NOT_CONFIRMED : Outcome.CANNOT_REACH);
            if (client.tooOld()) return unsent(code, leftover, Outcome.UPDATE_NEEDED);
            if (failure.outcome != PairingClient.Failure.Outcome.DENIED) return Outcome.UNCERTAIN;
            // The player has no new pairing. If this is not saved, the app only asks once too often.
            if (!leftover) try { file.endAttempt(); } catch (PairingFile.Failed ignored) { return Outcome.CODE_REFUSED; }
            return Outcome.CODE_REFUSED;
        } finally { client.close(); }
        return save(new PairingFile.Pairing(credential.origin.toString(), credential.pin, credential.bearer,
                credential.permission, credential.expiresAtUnixSeconds, Math.max(0, wallSeconds.getAsLong()), false), leftover)
                ? Outcome.PAIRED : Outcome.UNCERTAIN;
    }

    /** The player gives this pairing only once, so a full disk or a busy key store gets some time. */
    private boolean save(PairingFile.Pairing pairing, boolean leftover) {
        for (int i = 0;; i++) {
            try {
                file.save(pairing, leftover);
                return true;
            } catch (PairingFile.Failed failed) {
                // If only the last sync failed, it is stored.
                if (i == SAVE_PAUSES_MS.length) return pairing.equals(file.load().pairing());
                file.pause(SAVE_PAUSES_MS[i]);
            }
        }
    }

    /** With a leftover the attempt stays open: the owner has not looked at the player yet. */
    private Outcome unsent(PairingCode code, boolean leftover, Outcome outcome) {
        try { file.unsent(code.mark, leftover); }
        catch (PairingFile.Failed stillMarked) { /* This code is lost, and the app asks once too often. The reason is the same. */ }
        return outcome;
    }
}
