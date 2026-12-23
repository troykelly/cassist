package app.cassist.android;

import android.content.Context;
import android.net.ConnectivityManager;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import java.net.URI;
import java.util.ArrayDeque;
import java.util.concurrent.Executor;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/** The one paired player, and what the user is doing. Everything runs on the main thread. */
final class Home {
    enum Page { PLAYER, PAIR, BROWSE, OPTIONS, REMOVE }

    private static final int NETWORK_MS = 5000;

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Executor lane = handler::post;
    private final ExecutorService worker = Executors.newSingleThreadExecutor(task -> new Thread(task, "Cassist pairing"));
    private final PairingFile file;
    private final HomeNetwork network;
    private final PairingFlow flow;
    private final Runnable noNetwork = () -> { withoutNetwork = true; changed(); };
    private Runnable listener = () -> { };
    private PairingFile.Stored stored;
    private PlayerRuntime runtime;
    private DirectLocalSession.Binding binding;
    private boolean visible, running, withoutNetwork, saveFailed;

    // What the screens show and keep over a rotation. The code never goes into saved state.
    Page page = Page.PLAYER;
    String address = "", code = "";
    PairingFlow.Outcome problem;
    CommandResult answer;
    /** The old pairing of this phone is still in the list of the player. */
    boolean pairedAgain;
    BrowseResult listProblem;
    /** The folders above the open one. An empty string is the library. */
    final ArrayDeque<String> above = new ArrayDeque<>();
    String folder = "";

    Home(Context context) {
        var connectivity = context.getSystemService(ConnectivityManager.class);
        file = new PairingFile(context.getNoBackupFilesDir(), new AndroidKeyStoreKey());
        network = new HomeNetwork(connectivity, handler);
        flow = new PairingFlow(file, new HomeNetwork(connectivity, handler), worker, lane,
                task -> handler.postDelayed(task, NETWORK_MS), () -> System.currentTimeMillis() / 1000);
        load();
    }

    void listen(Runnable next) { listener = next; }
    private void changed() { listener.run(); }

    /** Null while the disk is being read. */
    PairingFile.Stored stored() { return stored; }
    PlayerView view() { return runtime == null ? null : runtime.view(); }
    boolean pairing() { return flow.running(); }
    /** The phone is in no network that leads to the player. */
    boolean withoutNetwork() { return withoutNetwork && binding == null; }
    boolean saveFailed() { return saveFailed; }

    void go(Page next) {
        page = next;
        problem = null;
        answer = null;
        if (next != Page.PAIR) code = "";
        if (next == Page.PAIR && address.isEmpty() && stored != null && stored.pairing() != null)
            address = stored.pairing().origin();
        if (next == Page.BROWSE && view() != null && view().folder() == null) open("", false);
        changed();
    }

    void load() {
        worker.execute(() -> {
            var next = file.load();
            lane.execute(() -> {
                disconnect();
                runtime = null;
                stored = next;
                var pairing = next.pairing();
                if (pairing != null) {
                    var origin = LocalOrigin.parse(URI.create(pairing.origin()));
                    runtime = new PlayerRuntime(new PlayerLink.Opener(origin, pairing.pin(), pairing.bearer(), () -> binding,
                            lane, new AndroidSilence(), SystemClock::elapsedRealtimeNanos), new PlayerRuntime.Around(SystemClock::elapsedRealtimeNanos, System::currentTimeMillis,
                            Math::random, (delay, work) -> {
                                handler.postDelayed(work, delay);
                                return () -> handler.removeCallbacks(work);
                            }), () -> markLive(pairing), pairing.expiresAtUnixSeconds() * 1000, pairing.wasLive());
                    runtime.observe(view -> changed());
                }
                connect();
                changed();
            });
        });
    }

    // Losing this mark only means that the app asks before it tries again.
    private void markLive(PairingFile.Pairing pairing) { worker.execute(() -> { try { file.markLive(pairing); } catch (PairingFile.Failed ignored) { return; } }); }

    // The connection exists only while somebody looks.

    void visible(boolean now) {
        visible = now;
        if (now) connect(); else disconnect();
    }

    private void connect() {
        if (!visible || running || runtime == null || flow.running()) return;
        running = true;
        withoutNetwork = false;
        handler.postDelayed(noNetwork, NETWORK_MS);
        network.start(LocalOrigin.parse(URI.create(stored.pairing().origin())), next -> {
            binding = next;
            if (next != null) {
                handler.removeCallbacks(noNetwork);
                withoutNetwork = false;
                runtime.start(); // Does nothing if it runs.
            } else withoutNetwork = true;
            changed();
        });
    }

    private void disconnect() {
        if (!running) return;
        running = false;
        handler.removeCallbacks(noNetwork);
        withoutNetwork = false;
        runtime.stop();
        network.stop();
        binding = null;
    }

    void retry() {
        if (runtime == null) return;
        if (binding == null) { disconnect(); connect(); }
        else runtime.retry();
        changed();
    }

    // Pairing

    void pair() {
        disconnect();
        problem = null;
        String once = code;
        flow.pair(address, once).thenAccept(outcome -> {
            boolean paired = outcome == PairingFlow.Outcome.PAIRED || outcome == PairingFlow.Outcome.PAIRED_AGAIN;
            pairedAgain = outcome == PairingFlow.Outcome.PAIRED_AGAIN;
            problem = paired ? null : outcome;
            // Keep the code only if it was certainly not sent.
            switch (outcome) {
                case INVALID_ADDRESS, INVALID_CODE, ADDRESS_MISMATCH, OTHER_PLAYER, NO_LOCAL_NETWORK, CANNOT_REACH,
                     NOT_CONFIRMED, CANCELLED, NOT_SAVED, STORE_UNAVAILABLE -> { }
                default -> code = "";
            }
            if (paired) { page = Page.PLAYER; address = ""; }
            load();
        });
        changed();
    }

    void cancelPairing() { flow.cancel(); }

    /** The user has looked for a leftover pairing on the player. */
    void leftoverDone() { change(file::endAttempt); }

    void remove() {
        disconnect();
        runtime = null;
        address = "";
        page = Page.PLAYER;
        change(file::forget);
    }

    private interface Change { void run() throws PairingFile.Failed; }

    private void change(Change change) {
        worker.execute(() -> {
            boolean failed = false;
            try { change.run(); } catch (PairingFile.Failed notSaved) { failed = true; }
            boolean result = failed;
            lane.execute(() -> { saveFailed = result; load(); });
        });
    }

    // Commands and folders

    void command(Player.Command command) {
        if (runtime == null) return;
        answer = null;
        runtime.command(command).thenAccept(result -> { answer = result; changed(); });
        changed();
    }

    /** <code>down</code>: Back leads to the folder that is open now. */
    void open(String id, boolean down) {
        if (runtime == null) return;
        if (id.isEmpty()) above.clear(); else if (down) above.addLast(folder);
        folder = id;
        listProblem = null;
        runtime.openFolder(id.isEmpty() ? null : id).thenAccept(this::listed);
        changed();
    }

    void more() {
        if (runtime == null) return;
        listProblem = null;
        runtime.moreOfFolder().thenAccept(this::listed);
        changed();
    }

    private void listed(BrowseResult result) {
        if (result == BrowseResult.REPLACED) return;
        listProblem = result == BrowseResult.LOADED ? null : result;
        changed();
    }

    /** True if Back stays inside the app. */
    boolean canGoBack() { return pairing() || page != Page.PLAYER; }

    void back() {
        if (pairing()) cancelPairing();
        else if (page == Page.BROWSE && !above.isEmpty()) open(above.removeLast(), false);
        else go(page == Page.REMOVE ? Page.OPTIONS : Page.PLAYER);
    }
}
