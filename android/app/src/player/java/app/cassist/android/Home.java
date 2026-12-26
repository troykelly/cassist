package app.cassist.android;

import android.content.Context;
import android.net.ConnectivityManager;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.provider.Settings;
import java.net.URI;
import java.security.SecureRandom;
import java.util.ArrayDeque;
import java.util.Map;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;
import java.util.function.BiFunction;
import java.util.function.Supplier;

/** The one paired player, and what the user is doing. Everything runs on the main thread. */
final class Home {
    enum Page { PLAYER, PAIR, BROWSE, OPTIONS, REMOVE, SIMULATION, ABOUT, PRIVACY, LICENCES }

    /** What the user saw last of a folder. */
    private record Level(String id, int row, int offset) { }
    private enum Move { DOWN, BACK, TOP, SAME }
    /** A change of the stored pairing that did not work, and that the user must hear about. */
    enum Undone { DONE, REMOVE }

    private static final int NETWORK_MS = 5000;

    private final Executor lane, worker;
    private final PlayerRuntime.Around around;
    private final PairingFile file;
    private final PairingFlow.Networks network;
    private final PairingFlow flow;
    private final Start start;
    private final BiFunction<PairingFile.Pairing, Supplier<DirectLocalSession.Binding>, Player.Opener> openers;
    /** The window that is shown. An older one can end after a newer one has begun. */
    private Object window;
    private Runnable listener = () -> { };
    private PairingFile.Stored stored;
    private PlayerRuntime runtime;
    private PlayerView.Access access;
    private DirectLocalSession.Binding binding;
    private Runnable patience = () -> { }, answerEnd = () -> { };
    private boolean visible, running, withoutNetwork, wantsRetry, goingBack;

    // What the screens show and keep over a rotation. The code never goes into saved state.
    Page page = Page.PLAYER;
    PairingFlow.Outcome problem;
    /** What a Cassist is called that this phone knows. */
    private String ownName = "Cassist";
    /** What others may call this phone. The person can change it. */
    String phone = "";
    CommandResult answer;
    /** How long an answer stays. A reader who needs more time can ask Android for it. */
    int answerMillis = 10_000;
    /** The failure that was shown when the last command was sent, or null. It says nothing about that command. */
    Shown.Failure failureBefore;
    /** An old pairing of this phone may still be in the list of the player. */
    boolean pairedAgain;
    boolean leftoverLater;
    Undone undone;
    BrowseResult listProblem;
    /** The folders above the open one. An empty identifier is the library. */
    private final ArrayDeque<Level> above = new ArrayDeque<>();
    private String folder = "";
    /** The first row that is visible in the open folder. <code>opened</code> changes when a screen must go there. */
    int row, offset, opened;

    static PlayerRuntime.Around around(Handler handler) {
        return new PlayerRuntime.Around(SystemClock::elapsedRealtimeNanos, System::currentTimeMillis, Math::random,
                (delay, work) -> {
                    handler.postDelayed(work, delay);
                    return () -> handler.removeCallbacks(work);
                });
    }

    Home(Context context) { this(context, new Handler(Looper.getMainLooper()), context.getSystemService(ConnectivityManager.class)); }

    private Home(Context context, Handler handler, ConnectivityManager connectivity) {
        this(new PairingFile(context.getNoBackupFilesDir(), new AndroidKeyStoreKey()), new HomeNetwork(connectivity, handler),
                new HomeNetwork(connectivity, handler), Executors.newSingleThreadExecutor(task -> new Thread(task, "Cassist pairing")),
                handler::post, around(handler),
                (pairing, binding) -> new PlayerLink.Opener(origin(pairing), pairing.pin(), pairing.bearer(), binding,
                        handler::post, new AndroidSilence(), SystemClock::elapsedRealtimeNanos), new NearbyNetwork(context, handler),
                new Knock(new KnockTls(), Executors.newCachedThreadPool(task -> new Thread(task, "Cassist search")), handler::post, new SecureRandom()));
        String name = Settings.Global.getString(context.getContentResolver(), Settings.Global.DEVICE_NAME);
        if (name != null) phone = name;
        ownName = context.getString(R.string.start_own_name);
    }

    Home(PairingFile file, PairingFlow.Networks network, PairingFlow.Networks forPairing, Executor worker, Executor lane,
         PlayerRuntime.Around around,
         BiFunction<PairingFile.Pairing, Supplier<DirectLocalSession.Binding>, Player.Opener> openers, Nearby.Ears ears, Knock knock) {
        this.file = file;
        this.network = network;
        this.worker = worker;
        this.lane = lane;
        this.around = around;
        this.openers = openers;
        flow = new PairingFlow(file, forPairing, worker, lane, task -> around.later().call(NETWORK_MS, task),
                () -> around.wallMillis().getAsLong() / 1000);
        start = new Start(ears, knock, around.later(), this::pair, this::changed);
        load();
    }

    private static LocalOrigin origin(PairingFile.Pairing pairing) { return LocalOrigin.parse(URI.create(pairing.origin())); }

    // The connection exists only while somebody looks.

    void show(Object next, Runnable changes) {
        window = next;
        listener = changes;
        visible = true;
        connect();
        start.visible(starting() && !pairing());
    }

    /** <code>turning</code>: the same window comes back at once, so the connection stays. */
    void hide(Object old, boolean turning) {
        if (old != window) return;
        listener = () -> { };
        if (turning) return;
        window = null;
        visible = false;
        start.visible(false);
        disconnect();
    }

    private void changed() {
        start.visible(visible && starting() && !pairing());
        listener.run();
    }

    /** Null while the disk is being read. */
    PairingFile.Stored stored() { return stored; }
    PlayerView view() { return runtime == null ? null : runtime.view(); }
    boolean pairing() { return flow.running(); }
    Start start() { return start; }
    /** The way to a pairing is shown, and not a message or the player. */
    boolean starting() {
        return pairing() || stored != null && problem != PairingFlow.Outcome.UNCERTAIN && (page == Page.PAIR || page == Page.PLAYER && runtime == null);
    }
    /** The phone is in no network that leads to the player. */
    boolean withoutNetwork() { return withoutNetwork && binding == null; }
    Shown.Network network() {
        return withoutNetwork() ? Shown.Network.NONE : running && binding == null ? Shown.Network.SEARCHING : Shown.Network.FOUND;
    }
    /** The user has asked for a new attempt, and the search for the network comes first. */
    boolean retrying() { return wantsRetry; }

    void go(Page next) {
        page = next;
        problem = null;
        answer(null);
        if (next == Page.PAIR || runtime != null) start.reset();
        if (next == Page.BROWSE && view() != null && view().folder() == null) open("", Move.TOP);
        changed();
    }

    /** "Try again" after the store could not be read. */
    void reload() {
        disconnect();
        runtime = null;
        stored = null;
        changed();
        load();
    }

    private void load() {
        worker.execute(() -> {
            var next = file.load();
            lane.execute(() -> {
                disconnect();
                runtime = null;
                stored = next;
                var pairing = next.pairing();
                start.nearby().own(pairing == null ? Map.of() : Map.of(pairing.pin(), ownName));
                if (pairing != null) {
                    runtime = new PlayerRuntime(openers.apply(pairing, () -> binding), around, () -> markLive(pairing),
                            pairing.expiresAtUnixSeconds() * 1000, pairing.wasLive());
                    access = null;
                    goingBack = false;
                    above.clear();
                    runtime.observe(this::seen);
                }
                connect();
                changed();
            });
        });
    }

    // Losing this mark only means that the app asks before it tries again.
    private void markLive(PairingFile.Pairing pairing) { worker.execute(() -> { try { file.markLive(pairing); } catch (PairingFile.Failed ignored) { return; } }); }

    private void seen(PlayerView view) {
        // What failed without a connection says nothing about the new one.
        if (view.access() == PlayerView.Access.LIVE && access != PlayerView.Access.LIVE
                && listProblem == BrowseResult.BROWSE_CLOSED) listProblem = null;
        access = view.access();
        changed();
    }

    private void connect() {
        if (!visible || running || runtime == null || flow.running()) return;
        running = true;
        withoutNetwork = false;
        patience = around.later().call(NETWORK_MS, () -> { withoutNetwork = true; changed(); });
        try { network.start(origin(stored.pairing()), this::found); }
        catch (RuntimeException refused) { withoutNetwork = true; }
    }

    private void found(DirectLocalSession.Binding next) {
        if (!running) return;
        binding = next;
        patience.run();
        withoutNetwork = next == null;
        // Without a network an attempt could only fail, and make the next wait longer.
        if (next == null) runtime.stop();
        else {
            runtime.start();
            if (wantsRetry) runtime.retry();
            wantsRetry = false;
        }
        changed();
    }

    private void disconnect() {
        if (!running) return;
        running = wantsRetry = withoutNetwork = false;
        patience.run();
        runtime.stop();
        network.stop();
        binding = null;
        answer(null); // An open command has just ended without one. The runtime keeps what is unconfirmed.
    }

    void retry() {
        if (runtime == null) return;
        if (binding == null) {
            disconnect();
            wantsRetry = true;
            connect();
        } else runtime.retry();
        changed();
    }

    // Pairing

    private void pair(PairingCode code) {
        if (pairing()) return;
        disconnect();
        problem = null;
        flow.pair(code, phone).thenAccept(this::paired);
        changed();
    }

    /** The message about the last attempt was closed. */
    void understood() {
        problem = null;
        changed();
    }

    /** The end of an attempt to pair, whatever it was. */
    void paired(PairingFlow.Outcome outcome) {
        boolean paired = outcome == PairingFlow.Outcome.PAIRED || outcome == PairingFlow.Outcome.PAIRED_AGAIN;
        pairedAgain = outcome == PairingFlow.Outcome.PAIRED_AGAIN;
        problem = paired ? null : outcome;
        if (outcome == PairingFlow.Outcome.UNCERTAIN) {
            leftoverLater = false; // This one is new.
            undone = null;
        }
        switch (outcome) {
            case PAIRED, PAIRED_AGAIN -> { page = Page.PLAYER; start.reset(); }
            // It was not used and can still work.
            case NO_LOCAL_NETWORK, CANNOT_REACH, NOT_CONFIRMED, CANCELLED, NOT_SAVED, STORE_UNAVAILABLE, UPDATE_NEEDED -> { }
            default -> start.codeIsGone();
        }
        load();
    }

    void cancelPairing() { flow.cancel(); }

    /** The user has looked for a leftover pairing on the player. */
    void leftoverDone() { change(Undone.DONE, file::endAttempt); }

    void remove() {
        disconnect();
        runtime = null;
        page = Page.PLAYER;
        start.reset();
        change(Undone.REMOVE, file::forget);
    }

    private interface Change { void run() throws PairingFile.Failed; }

    private void change(Undone what, Change change) {
        undone = null;
        worker.execute(() -> {
            Undone result = null;
            try { change.run(); } catch (PairingFile.Failed notSaved) { result = what; }
            var failed = result;
            lane.execute(() -> { undone = failed; load(); });
        });
    }

    // Commands and folders

    /** An answer is about one moment, so it does not stay. */
    private void answer(CommandResult next) {
        answerEnd.run();
        answer = next;
        answerEnd = next == null ? () -> { } : around.later().call(answerMillis, () -> { answer = null; changed(); });
    }

    void command(Player.Command command) {
        var asked = runtime;
        if (asked == null) return;
        answer(null);
        failureBefore = Shown.failure(asked.view());
        asked.command(command).thenAccept(result -> {
            if (asked != runtime) return;
            answer(result);
            changed();
        });
        changed();
    }

    void openFolder(String id) { open(id, Move.DOWN); }
    void openLibrary() { open("", Move.TOP); }
    void openAgain() { open(folder, Move.SAME); }

    /** The way back changes only when the folder is there. Until then the old one is still shown. */
    private void open(String id, Move move) {
        var asked = runtime;
        if (asked == null) return;
        listProblem = null;
        goingBack = move == Move.BACK;
        asked.openFolder(id.isEmpty() ? null : id).thenAccept(result -> {
            if (asked != runtime || result == BrowseResult.REPLACED) return;
            goingBack = false;
            if (result == BrowseResult.BROWSE_GONE && move == Move.BACK) {
                above.clear(); // The player has forgotten the way back.
                open("", Move.TOP);
                return;
            }
            if (result == BrowseResult.LOADED) {
                var place = new Level(id, 0, 0);
                if (move == Move.DOWN) above.addLast(new Level(folder, row, offset));
                if (move == Move.BACK) place = above.removeLast();
                if (move == Move.TOP) above.clear();
                folder = id;
                row = place.row();
                offset = place.offset();
                opened++;
            }
            listed(result);
        });
        changed();
    }

    void more() {
        var asked = runtime;
        if (asked == null) return;
        listProblem = null;
        asked.moreOfFolder().thenAccept(result -> { if (asked == runtime) listed(result); });
        changed();
    }

    private void listed(BrowseResult result) {
        if (result == BrowseResult.REPLACED) return;
        listProblem = result == BrowseResult.LOADED ? null : result;
        changed();
    }

    /** True if Back stays inside the app. */
    boolean canGoBack() { return pairing() || page != Page.PLAYER || starting() && start.canGoBack(); }

    void back() {
        if (pairing()) cancelPairing();
        else if (starting() && start.canGoBack()) {
            problem = null;
            start.back();
        }
        else if (page == Page.BROWSE && !goingBack && !above.isEmpty() && view() != null && !view().stale() && view().folder() != null)
            open(above.getLast().id(), Move.BACK);
        else go(page == Page.PRIVACY || page == Page.LICENCES || page == Page.SIMULATION ? Page.ABOUT : page == Page.REMOVE || page == Page.ABOUT && runtime != null ? Page.OPTIONS : Page.PLAYER);
    }
}
