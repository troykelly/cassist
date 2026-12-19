package app.cassist.android;

import java.util.Arrays;
import java.util.ArrayDeque;
import java.lang.ref.WeakReference;
import java.util.List;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import java.util.function.Function;
import java.util.function.LongSupplier;

/** One foreground lifetime. The trusted adapter serializes intents and delivery on its presentation lane. */
final class ForegroundLibrary implements AutoCloseable {
    enum Stage { IDLE, SELECTED, PAIRING, PAIRED, CONNECTING, LIVE, RETIRING, UNAVAILABLE, DENIED, UNSUPPORTED, PAIR_UNCERTAIN, CLOSED }
    static final class Selection { private Selection() {} }
    static final class ReadView { private ReadView() {} }
    record State(Stage stage, ReadView view) {}
    /** Null value on a failed explicit read; never exposes a transport exception. */
    record Result<T>(T value) { boolean succeeded() { return value != null; } }

    private final SelectionEvents.Dispatcher dispatcher;
    private final LongSupplier elapsed;
    private Consumer<State> observer;
    private Selection selected;
    private DirectLocalSession.Binding binding;
    private Stage stage = Stage.IDLE;
    private PairTask worker;
    private PairTask pair;
    private DirectLocalSession owner;
    private DirectLocalSession.Selection socketSelection;
    private DirectLocalSession.LibraryView libraryView;
    private ReadView view;
    private ReadTask<?> read;
    private boolean delivering;
    private int retiring;
    // One drain on the platform lane; at most one completion each for pair/read
    // plus direct mailbox/start signals. Fail closed on overflow.
    private final ArrayDeque<Runnable> deliveries = new ArrayDeque<>(4);
    private boolean scheduled;

    private static final class PairTask {
        final Selection selection;
        DirectLocalSession.Binding binding;
        PairingClient client;
        Thread thread;
        PairingClient.Credential receipt;
        Stage failure;
        PairTask(Selection selection, DirectLocalSession.Binding binding) {
            this.selection = selection; this.binding = binding; client = new PairingClient(binding);
        }
    }

    private static final class ReadTask<T> {
        final ReadView view;
        final DirectLocalSession owner;
        final DirectLocalSession.LibraryView libraryView;
        Consumer<Result<T>> callback;
        T value;
        ReadTask(ReadView view, DirectLocalSession owner, DirectLocalSession.LibraryView libraryView, Consumer<Result<T>> callback) {
            this.view = view; this.owner = owner; this.libraryView = libraryView; this.callback = callback;
        }
        void clear() { callback = null; value = null; }
    }

    private record Retired(PairingClient client, DirectLocalSession owner) {
        void close() {
            if (client != null) client.close();
            if (owner != null) owner.close();
        }
    }

    ForegroundLibrary(LongSupplier elapsed, SelectionEvents.Dispatcher dispatcher, Consumer<State> observer) {
        this.elapsed = Objects.requireNonNull(elapsed);
        this.dispatcher = Objects.requireNonNull(dispatcher);
        this.observer = Objects.requireNonNull(observer);
    }

    // Intent callbacks cannot recursively start work. The adapter may enqueue another intent on its lane.
    private boolean available() { return stage != Stage.CLOSED && !delivering && retiring == 0; }

    Selection choose(DirectLocalSession.Binding next) {
        Objects.requireNonNull(next);
        LocalOrigin.requireLocal(next.address()); // Validate before disturbing the current selection.
        final Retired old;
        final Selection result;
        synchronized (this) {
            if (!available() || !next.valid()) return null;
            old = retire(Stage.SELECTED);
            binding = next;
            selected = result = new Selection();
            retiring++;
        }
        finishRetirement(old);
        synchronized (this) { return selected == result && stage == Stage.SELECTED && next.valid() ? result : null; }
    }

    boolean pair(Selection expected, byte[] authenticatedEnvelope) {
        if (authenticatedEnvelope == null || authenticatedEnvelope.length == 0 || authenticatedEnvelope.length > 1024) return false;
        final PairTask job;
        final byte[] copy;
        synchronized (this) {
            if (!available() || stage != Stage.SELECTED || expected == null || expected != selected || !binding.valid()) return false;
            if (!workerRetired()) return false;
            job = new PairTask(selected, binding);
            copy = authenticatedEnvelope.clone();
            worker = pair = job;
            stage = Stage.PAIRING;
        }
        emit();
        // One physical worker, never an executor queue. Do not recycle a cancelled
        // ticket until its actual thread has terminated (not merely a Future state).
        try {
            var thread = new Thread(() -> redeem(job, copy), "Cassist foreground pairing");
            thread.setDaemon(true);
            synchronized (this) {
                // Retirement and start share this linearization point. A terminal
                // owner never reports an unstarted Thread as retired and then starts it.
                if (pair != job) {
                    Arrays.fill(copy, (byte)0);
                    worker = null;
                    return false;
                }
                job.thread = thread;
                thread.start();
            }
            return true;
        } catch (RuntimeException failure) {
            Arrays.fill(copy, (byte)0);
            failClosed();
            synchronized (this) { if (worker == job) worker = null; }
            return false;
        }
    }

    private void redeem(PairTask job, byte[] envelope) {
        PairingClient.Credential receipt = null;
        Stage failure = Stage.UNAVAILABLE;
        try {
            receipt = job.client.redeemTrustedEnvelope(envelope);
            if (receipt.engineInstance == null) { receipt = null; failure = Stage.UNSUPPORTED; }
            else if (!"read".equals(receipt.permission) || receipt.binding != job.binding) { receipt = null; failure = Stage.DENIED; }
        } catch (PairingClient.Failure refusal) {
            failure = switch (refusal.outcome) {
                case DENIED -> Stage.DENIED;
                case UNCERTAIN -> Stage.PAIR_UNCERTAIN;
                case UNAVAILABLE -> Stage.UNAVAILABLE;
            };
        } catch (RuntimeException ignored) {
            // No raw provider, credential, transport or platform exception leaves the owner.
        } finally {
            Arrays.fill(envelope, (byte)0);
            job.client.close();
            boolean current;
            synchronized (this) {
                current = pair == job && selected == job.selection && binding == job.binding;
                if (current) { job.receipt = receipt; job.failure = failure; }
                job.client = null;
                if (!current) job.binding = null;
            }
            if (current) post(() -> finishPair(job));
        }
    }

    private void finishPair(PairTask job) {
            final PairingClient.Credential receipt;
        final DirectLocalSession.Binding pairedBinding;
        synchronized (this) {
            if (pair != job || selected != job.selection || binding != job.binding || stage != Stage.PAIRING) return;
            pairedBinding = job.binding;
            boolean hadReceipt = job.receipt != null;
            receipt = pairedBinding.valid() ? job.receipt : null;
            job.binding = null;
            job.receipt = null;
            pair = null;
            if (receipt == null) {
                selected = null; binding = null;
                // A valid receipt may have been queued before the exact binding died.
                stage = hadReceipt || job.failure == Stage.PAIR_UNCERTAIN ? Stage.PAIR_UNCERTAIN
                        : pairedBinding.valid() ? job.failure : Stage.UNAVAILABLE;
            }
        }
        if (receipt == null) { emit(); return; }
        // Receipt expiry is enforced by the actual engine at authenticated admission and during its lease.
        var fresh = DirectLocalSession.libraryOnly(elapsed, this::post);
        var authority = fresh.acceptTrustedPairing(null, receipt);
        var selection = authority == null ? null : fresh.selectNetwork(authority, null, pairedBinding);
        boolean installed;
        synchronized (this) {
            installed = selection != null && stage == Stage.PAIRING && selected == job.selection && binding == pairedBinding && pairedBinding.valid();
            if (installed) { owner = fresh; socketSelection = selection; stage = Stage.PAIRED; }
        }
        if (!installed) {
            fresh.close();
            if (!pairedBinding.valid()) endPairAfterInvalidation(job.selection, pairedBinding); else failClosed();
            return;
        }
        if (fresh.attachLibrary(event -> onLibrary(fresh, job.selection, event)) == null) { failClosed(); return; }
        if (!emit() && !pairedBinding.valid()) endPairAfterInvalidation(job.selection, pairedBinding);
    }

    private void endPairAfterInvalidation(Selection expected, DirectLocalSession.Binding network) {
        Retired old;
        synchronized (this) {
            if (selected != expected || binding != network) return;
            old = retire(Stage.PAIR_UNCERTAIN);
            retiring++;
        }
        finishRetirement(old);
    }

    boolean connect(Selection expected) {
        final DirectLocalSession active;
        final DirectLocalSession.Selection network;
        synchronized (this) {
            if (!available() || stage != Stage.PAIRED || expected == null || expected != selected || !binding.valid()) return false;
            active = owner; network = socketSelection; stage = Stage.CONNECTING;
        }
        emit();
        synchronized (this) { if (owner != active || selected != expected || !binding.valid()) return false; }
        // Socket success is not authority to publish a view. Only the direct owner's mailbox is.
        active.connectLibrary(network).whenComplete((ignored, failure) -> {
            if (failure != null) post(() -> {
                // Preserve an affirmative failure even if the terminal mailbox
                // has not drained yet. Success never publishes a view here.
                var status = active.libraryStatus();
                if (status.stage() == DirectLocalSession.Stage.IDLE)
                    status = new DirectLocalSession.LibraryEvent(DirectLocalSession.Stage.UNAVAILABLE, null);
                if (status.stage() != DirectLocalSession.Stage.LIVE) onLibrary(active, expected, status);
            });
        });
        return true;
    }

    private void onLibrary(DirectLocalSession active, Selection expected, DirectLocalSession.LibraryEvent event) {
        Retired old = null;
        synchronized (this) {
            if (owner != active || selected != expected) return;
            switch (event.stage()) {
                case IDLE, CONNECTING -> { return; }
                case LIVE -> {
                    if (!binding.valid() || !active.isLibraryLive(event.view())) return;
                    if (libraryView != event.view()) { libraryView = event.view(); view = new ReadView(); }
                    stage = Stage.LIVE;
                }
                case RETIRING -> {
                    if (stage != Stage.LIVE) return; // The mailbox can sample an unopened socket during setup.
                    clearRead(); libraryView = null; view = null; stage = Stage.RETIRING;
                }
                case DENIED, UNSUPPORTED, UNAVAILABLE -> {
                    old = retire(Stage.valueOf(event.stage().name()));
                    retiring++;
                }
            }
        }
        if (old != null) finishRetirement(old); else emit();
    }

    boolean lost(Selection expected) {
        final Retired old;
        synchronized (this) {
            if (!available() || expected == null || expected != selected) return false;
            old = retire(Stage.UNAVAILABLE); retiring++;
        }
        finishRetirement(old);
        return true;
    }

    /** Safe reentry check after close: no waiting or cancellation on the presentation lane. */
    synchronized boolean retired() {
        return stage == Stage.CLOSED && retiring == 0 && workerRetired();
    }

    // Under the owner monitor; NEW is not retired.
    private boolean workerRetired() {
        return worker == null || worker.thread != null && worker.thread.getState() == Thread.State.TERMINATED;
    }

    private void clearRead() { if (read != null) { read.clear(); read = null; } }

    // Monitor only: promptly clear protected projection and references before physical retirement.
    private Retired retire(Stage next) {
        var old = new Retired(pair == null ? null : pair.client, owner);
        if (pair != null) {
            pair.receipt = null;
            if (pair.client == null) pair.binding = null;
        }
        pair = null; owner = null; socketSelection = null; selected = null; binding = null;
        clearRead(); libraryView = null; view = null; stage = next;
        return old;
    }

    private void finishRetirement(Retired old) {
        try { emit(); }
        finally { try { old.close(); } finally { synchronized (this) { retiring--; } } }
    }

    // May run on a worker when the presentation lane refuses dispatch. No observer invocation.
    private void failClosed() {
        final Retired old;
        synchronized (this) {
            if (stage == Stage.CLOSED) return;
            old = retire(Stage.CLOSED); observer = null; deliveries.clear();
            retiring++;
        }
        try { old.close(); }
        finally { synchronized (this) { retiring--; } }
    }

    private boolean post(Runnable work) {
        boolean overflow;
        synchronized (this) {
            if (stage == Stage.CLOSED) return false;
            overflow = deliveries.size() == 4;
            if (!overflow) {
                deliveries.addLast(work);
                if (scheduled) return true;
                scheduled = true;
            }
        }
        if (overflow) { failClosed(); return false; }
        return scheduleDrain();
    }

    private boolean scheduleDrain() {
        try { if (dispatcher.post(new Delivery(new WeakReference<>(this)))) return true; }
        catch (RuntimeException ignored) { }
        failClosed();
        return false;
    }

    private record Delivery(WeakReference<ForegroundLibrary> target) implements Runnable {
        @Override public void run() { var current = target.get(); if (current != null) current.drain(); }
    }

    private void drain() {
        final Runnable next;
        synchronized (this) { next = deliveries.pollFirst(); }
        try { if (next != null) next.run(); }
        catch (RuntimeException ignored) { failClosed(); }
        boolean again;
        synchronized (this) {
            again = stage != Stage.CLOSED && !deliveries.isEmpty();
            if (!again) scheduled = false;
        }
        if (again) scheduleDrain();
    }

    private boolean emit() {
        final Consumer<State> listener;
        final State state;
        synchronized (this) {
            if (observer == null || delivering) return false;
            if (binding != null && !binding.valid() && stage != Stage.RETIRING) return false;
            if (stage == Stage.LIVE && !owner.isLibraryLive(libraryView)) return false;
            listener = observer; state = new State(stage, view); delivering = true;
        }
        try { listener.accept(state); }
        catch (RuntimeException ignored) { failClosed(); }
        finally { synchronized (this) { delivering = false; } }
        return true;
    }

    private boolean live(ReadView expected) {
        return stage == Stage.LIVE && expected != null && expected == view && binding.valid() && owner.isLibraryLive(libraryView);
    }

    private <T> boolean read(ReadView expected, Function<ReadTask<T>, CompletableFuture<T>> intent, Consumer<Result<T>> callback) {
        Objects.requireNonNull(callback);
        final ReadTask<T> job;
        synchronized (this) {
            if (!available() || !live(expected) || read != null) return false;
            job = new ReadTask<>(expected, owner, libraryView, callback); read = job;
        }
        intent.apply(job).whenComplete((value, failure) -> {
            synchronized (this) {
                if (read != job || !live(job.view)) return;
                job.value = failure == null ? value : null;
            }
            post(() -> finishRead(job));
        });
        return true;
    }

    private <T> void finishRead(ReadTask<T> job) {
        final Consumer<Result<T>> callback;
        final Result<T> result;
        synchronized (this) {
            if (read != job) return;
            read = null;
            if (!live(job.view) || owner != job.owner || libraryView != job.libraryView) { job.clear(); return; }
            callback = job.callback; result = new Result<>(job.value); job.clear(); delivering = true;
        }
        try { callback.accept(result); }
        catch (RuntimeException ignored) { failClosed(); }
        finally { synchronized (this) { delivering = false; } }
    }

    boolean providers(ReadView view, Consumer<Result<List<LibraryBrowse.Provider>>> callback) { return read(view, t -> t.owner.libraryProviders(t.libraryView), callback); }
    boolean roots(ReadView view, LibraryBrowse.Provider provider, Consumer<Result<LibraryBrowse.Page>> callback) { return read(view, t -> t.owner.libraryRoots(t.libraryView, provider), callback); }
    boolean children(ReadView view, LibraryBrowse.Item item, Consumer<Result<LibraryBrowse.Page>> callback) { return read(view, t -> t.owner.libraryChildren(t.libraryView, item), callback); }
    boolean more(ReadView view, Consumer<Result<LibraryBrowse.Page>> callback) { return read(view, t -> t.owner.libraryMore(t.libraryView), callback); }
    boolean refresh(ReadView view, Consumer<Result<LibraryBrowse.Page>> callback) { return read(view, t -> t.owner.libraryRefresh(t.libraryView), callback); }
    boolean back(ReadView view, Consumer<Result<LibraryBrowse.Page>> callback) { return read(view, t -> t.owner.libraryBack(t.libraryView), callback); }
    boolean detail(ReadView view, LibraryBrowse.Item item, Consumer<Result<LibraryBrowse.AudioDetail>> callback) { return read(view, t -> t.owner.libraryDetail(t.libraryView, item), callback); }

    @Override public void close() {
        final Retired old;
        synchronized (this) {
            if (stage == Stage.CLOSED) return;
            old = retire(Stage.CLOSED); deliveries.clear();
            retiring++;
        }
        try { emit(); }
        finally {
            synchronized (this) { observer = null; }
            try { old.close(); }
            finally { synchronized (this) { retiring--; } }
        }
    }
}
