package app.cassist.android;

import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.LinkedHashMap;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.ThreadLocalRandom;
import javax.net.ssl.SSLPeerUnverifiedException;
import javax.net.ssl.SSLHandshakeException;
import org.json.JSONObject;

final class Controller {
    private final MainActivity ui;
    private final CredentialStore store;
    private final ConnectivityManager connectivity;
    private final Handler main = new Handler(Looper.getMainLooper());
    // One process-wide serial lane also prevents rotated Activities racing Keystore operations.
    private static final ExecutorService worker = Executors.newSingleThreadExecutor();
    private LanApi.Credential credential;
    private LanApi api;
    private volatile LanApi running;
    // Worker-only; keep one ledger across Activity recreation in this process.
    private static final Map<String, Long> attemptedGrants = new LinkedHashMap<>();
    private volatile int retryGeneration;
    private LanApi.Session current;
    private LanApi.Observation evidence;
    private String selected, instance, title, note;
    private String acceptedRevision;
    private boolean busy, offline, blocked, commandPending;
    private long retryNotBefore;
    private int epoch;
    private volatile boolean closed;
    private long backoff = 1000;
    private List<String> queue = Collections.emptyList();
    private Map<String, String> names = Collections.emptyMap();
    private final Runnable tick = () -> poll(false);
    private final Runnable freshness = this::render;

    Controller(MainActivity ui) {
        this.ui = ui;
        store = new CredentialStore(ui);
        connectivity = ui.getSystemService(ConnectivityManager.class);
    }

    void start() {
        if (closed || ui.lanDenied()) return;
        if (credential != null) {
            long wait = retryNotBefore - SystemClock.elapsedRealtime();
            if (wait > 0) { render(); main.postDelayed(this::refresh, wait); }
            else refresh();
            return;
        }
        int attempt = ++epoch;
        worker.execute(() -> {
            LanApi.Credential result = null;
            try { result = store.load(); }
            catch (Exception ex) { deliver(attempt, () -> ui.disconnected("The saved pairing is unavailable. Use fresh details from your engine operator.")); return; }
            LanApi.Credential loaded = result;
            deliver(attempt, () -> {
                credential = loaded;
                if (loaded == null) ui.findEngines();
                else refresh();
            });
        });
    }

    private Network localNetwork() throws IOException {
        Network active = connectivity.getActiveNetwork();
        if (isLan(active)) return active;
        // An offline Wi-Fi link can coexist with a cellular default route.
        for (Network network : connectivity.getAllNetworks()) if (isLan(network)) return network;
        throw new IOException("Local network unavailable");
    }

    private boolean isLan(Network network) {
        if (network == null) return false;
        NetworkCapabilities caps = connectivity.getNetworkCapabilities(network);
        return caps != null && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                && (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) || caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET));
    }

    void pair(Trust.Envelope details, String hint) {
        if (closed || ui.lanDenied()) return;
        advance(); int attempt = epoch;
        ui.stopSearch(); ui.pairWaiting();
        worker.execute(() -> {
            String problem = "Pairing could not be completed. If the grant may have been sent, ask your engine operator to revoke the uncertain pairing before issuing new details.";
            try {
                LanApi pairing = track(attempt, new LanApi(localNetwork(), details.origin, details.pin, null));
                long start = SystemClock.elapsedRealtime();
                String fingerprint = Trust.encoded(MessageDigest.getInstance("SHA-256").digest(details.grant.getBytes(StandardCharsets.US_ASCII)));
                synchronized (attemptedGrants) {
                    attemptedGrants.entrySet().removeIf(row -> row.getValue() <= start);
                    if (attemptedGrants.containsKey(fingerprint) || attemptedGrants.size() >= 64)
                        throw new IOException("Fresh grant required");
                    attemptedGrants.put(fingerprint, start + 360000);
                }
                JSONObject body = LanApi.redemption(details);
                LanApi.Credential result = null;
                for (int i = 0; i < 2; i++) {
                    try { result = pairing.pair(body); break; }
                    catch (SSLHandshakeException | SSLPeerUnverifiedException ex) {
                        if (i == 0 && isCurrent(attempt)) {
                            synchronized (attemptedGrants) { attemptedGrants.remove(fingerprint); } // No HTTP sent.
                            deliver(attempt, () -> ui.pairError(hint, "", details, true)); return;
                        }
                        throw ex;
                    } catch (IOException ex) {
                        long wait = 350;
                        if (ex instanceof LanApi.Failure f) {
                            if (f.status == 403 && f.type.equals("/problems/invalid_pairing_grant")) {
                                deliver(attempt, () -> ui.pairError(hint,
                                        "This grant was rejected, expired, or already used. Get a new one-use grant from your engine operator.", details, false));
                                return;
                            }
                            if (f.status != 429 && f.status != 503) throw ex;
                            wait = Math.max(wait, Math.min(60, f.retrySeconds) * 1000);
                        }
                        if (i != 0 || !isCurrent(attempt) || SystemClock.elapsedRealtime() - start + wait + 6000 >= 60000) throw ex;
                        Thread.sleep(wait);
                        if (closed || !isCurrent(attempt)) throw ex;
                    }
                }
                if (result == null) throw new IOException("No receipt");
                if (!isCurrent(attempt)) throw new IOException("Pairing interrupted");
                store.save(result);
                // The worker is serial: a pending Forget cannot race another save.
                if (!isCurrent(attempt)) { store.clear(); throw new IOException("Pairing interrupted"); }
                LanApi.Credential stored = result;
                deliver(attempt, () -> { credential = stored; selected = null; note = null; refresh(); });
            } catch (Exception ex) { deliver(attempt, () -> ui.pairError(hint, problem, details, false)); }
        });
    }

    private volatile int currentEpoch;
    private boolean isCurrent(int attempt) { return !closed && currentEpoch == attempt; }

    private LanApi track(int attempt, LanApi client) throws IOException {
        running = client;
        if (!isCurrent(attempt)) { client.cancel(); throw new IOException("Request cancelled"); }
        return client;
    }

    private void advance() {
        currentEpoch = ++epoch;
        LanApi client = running;
        running = null;
        if (client != null) client.cancel();
    }

    void refresh() {
        if (credential == null || ui.lanDenied() || closed || (blocked && api == null) || SystemClock.elapsedRealtime() < retryNotBefore) return;
        advance(); int attempt = epoch;
        main.removeCallbacks(tick); main.removeCallbacks(freshness);
        busy = true; offline = current != null; blocked = false; evidence = null; render();
        LanApi.Credential saved = credential;
        String desired = selected;
        worker.execute(() -> {
            if (!isCurrent(attempt)) return;
            try {
                if (saved.expires() <= System.currentTimeMillis() / 1000) throw new LanApi.Failure(401, 0);
                LanApi fresh = track(attempt, new LanApi(localNetwork(), saved.origin(), saved.pin(), saved.token()));
                List<String> ids = fresh.sessions();
                String choice = ids.contains(desired == null ? "" : desired) ? desired : ids.size() == 1 ? ids.get(0) : null;
                LanApi.Session snapshot = choice == null ? null : fresh.session(choice);
                Map<String, String> labels = snapshot == null ? Collections.emptyMap() : labels(fresh, snapshot);
                LanApi.Observation observation = snapshot == null || snapshot.active() == null ? null : fresh.observe(snapshot);
                deliver(attempt, () -> {
                    if (instance != null && !fresh.engineInstance().equals(instance)) {
                        note = commandPending || acceptedRevision != null
                                ? "The engine restarted. The previous action was not confirmed or resent."
                                : "The engine restarted. This is a new snapshot.";
                        acceptedRevision = null;
                    } else if ("Connection lost or response unavailable. Check your local network and refresh.".equals(note)) {
                        note = null;
                    }
                    api = fresh; instance = fresh.engineInstance(); selected = choice;
                    if (ids.size() > 1 && choice == null) {
                        current = null; busy = false; commandPending = false;
                        ui.pickSession(ids, id -> { selected = id; refresh(); });
                    } else {
                        commandPending = false; names = labels; publish(snapshot, observation); schedule(snapshot == null ? 5000 : 1000);
                    }
                });
            } catch (Exception ex) { deliver(attempt, () -> failure(ex)); }
        });
    }

    private void poll(boolean afterWrite) {
        if (api == null || current == null) { refresh(); return; }
        if (!ui.active() || ui.lanDenied() || blocked || (busy && !afterWrite)) return;
        int attempt = epoch;
        LanApi client = api;
        LanApi.Session before = current;
        worker.execute(() -> {
            if (!isCurrent(attempt)) return;
            try {
                LanApi.Session snapshot;
                if (afterWrite) snapshot = client.session(before.id());
                else {
                    LanApi.Session next;
                    try {
                        next = client.invalidated(before) ? client.session(before.id()) : before;
                        retryGeneration = 0;
                    } catch (LanApi.Failure f) {
                        if (f.status != 410) throw f;
                        next = client.session(before.id());
                        if (next.cursor().equals(before.cursor()) && ++retryGeneration >= 2)
                            throw new IOException("Engine repeatedly expired the same cursor");
                        if (!next.cursor().equals(before.cursor())) retryGeneration = 0;
                    }
                    snapshot = next;
                }
                Map<String, String> labels = snapshot.queue().equals(before.queue()) ? null : labels(client, snapshot);
                LanApi.Observation observation = snapshot.active() == null ? null : client.observe(snapshot);
                deliver(attempt, () -> {
                    if (labels != null) names = labels;
                    if (afterWrite && acceptedRevision != null && !acceptedRevision.equals(snapshot.revision()))
                        note = "The engine accepted the request, but this snapshot has a different revision. Check the current session.";
                    acceptedRevision = null;
                    publish(snapshot, observation); commandPending = false; schedule(1000);
                });
            } catch (Exception ex) {
                deliver(attempt, () -> {
                    if (ex instanceof LanApi.Failure f && f.status == 404) { selected = null; refresh(); }
                    else failure(ex);
                });
            }
        });
    }

    private Map<String, String> labels(LanApi client, LanApi.Session snapshot) throws LanApi.Failure {
        try { return client.sourceNames(snapshot); }
        catch (LanApi.Failure f) { if (f.status == 401 || f.status == 429 || f.status == 503) throw f; }
        catch (Exception invalid) { /* Optional labels do not confer authority. */ }
        return Collections.emptyMap();
    }

    private void publish(LanApi.Session snapshot, LanApi.Observation observation) {
        current = snapshot; evidence = observation; busy = false; offline = false;
        if (retryGeneration == 0) backoff = 1000;
        title = null;
        List<String> list = new ArrayList<>();
        if (snapshot != null) {
            for (LanApi.Entry entry : snapshot.queue()) {
                String name = names.getOrDefault(entry.sourceId(), "Source " + entry.sourceId());
                list.add(name);
                if (entry.id().equals(snapshot.active())) title = name;
            }
        }
        queue = Collections.unmodifiableList(list);
        render();
        main.removeCallbacks(freshness);
        if (observation != null && observation.until() > 0)
            main.postDelayed(freshness, Math.max(0, observation.until() - SystemClock.elapsedRealtime()));
    }

    private void command() {
        if (busy || offline || blocked || (evidence != null && evidence.mismatch()) || api == null || current == null || !api.canControl(current)) return;
        // Fence any in-flight poll using an epoch. The click acts on the snapshot the user saw.
        // Keep the client alive: the worker serializes a previously queued read before this write.
        int attempt = ++epoch; currentEpoch = epoch;
        LanApi client = api; LanApi.Session snapshot = current;
        boolean pause = snapshot.state().equals("playing"); String action = pause ? "Pause" : "Play";
        main.removeCallbacks(tick); main.removeCallbacks(freshness);
        evidence = null; busy = true; commandPending = true; note = action + " requested. Playback is not confirmed."; render();
        worker.execute(() -> {
            try {
                track(attempt, client);
                LanApi.Receipt receipt = client.send(snapshot);
                deliver(attempt, () -> {
                    acceptedRevision = receipt.revision();
                    note = "The engine accepted " + action + " as intent. The audible change is not confirmed.";
                    render(); main.postDelayed(() -> { if (attempt == epoch) poll(true); }, 1000);
                });
            } catch (Exception ex) {
                deliver(attempt, () -> {
                    if (ex instanceof LanApi.Failure f && (f.status == 409 || f.status == 412 || f.status == 403 || f.status == 404)) {
                        commandPending = false;
                        note = action + " was not applied. Check the refreshed session before choosing a new action.";
                        if (f.status == 404) selected = null;
                        refresh();
                    } else failure(ex);
                });
            }
        });
    }

    private void failure(Exception ex) {
        busy = false; offline = true; evidence = null;
        if (ui.lanDenied()) { stop(); ui.showPermission(); return; }
        blocked = ex instanceof SSLHandshakeException || ex instanceof SSLPeerUnverifiedException;
        long retry = 0;
        if (ex instanceof LanApi.Failure f) {
            blocked |= f.status == 401;
            // Honor minimum server delay, even for an explicit Refresh tap.
            retry = Math.min(86400, f.retrySeconds) * 1000;
            retryNotBefore = SystemClock.elapsedRealtime() + retry;
            if (f.status == 401) {
                advance(); api = null; current = null;
                main.removeCallbacks(tick); main.removeCallbacks(freshness);
                note = "The saved pairing is no longer accepted. Forget it and use new operator-issued details.";
            }
        }
        if (ex instanceof SSLHandshakeException || ex instanceof SSLPeerUnverifiedException)
            note = "Can’t verify this engine. Check the operator’s trusted details. No credentials were sent on the failed connection.";
        else if (commandPending && !blocked) note = "The playback action wasn’t confirmed. Audio may still be playing. Refresh never resends it.";
        else if (!blocked && note == null) note = "Connection lost or response unavailable. Check your local network and refresh.";
        commandPending = false;
        render();
        if (!blocked) {
            int attempt = epoch;
            long wait = Math.max(retry, ThreadLocalRandom.current().nextLong(backoff, backoff + Math.max(1, backoff / 2)));
            backoff = Math.min(30000, backoff * 2);
            main.postDelayed(() -> { if (attempt == epoch && ui.active()) refresh(); }, wait);
        }
    }

    void render() {
        if (!ui.active() || ui.lanDenied()) return;
        LanApi.View view = null;
        if (!blocked && current != null && !current.state().equals("stopped")) {
            boolean observed = !busy && !offline && evidence != null && evidence.until() > SystemClock.elapsedRealtime();
            boolean coherent = evidence == null || !evidence.mismatch();
            boolean can = coherent && api != null && api.canControl(current);
            view = new LanApi.View(api.engineLabel(), offline || !coherent ? "last-" + current.state() : current.state(), title,
                    observed, observed ? evidence.seconds() : null, can, api.temporarilyUnavailable(current), queue);
        } else if (credential != null && !busy && !offline && !blocked) {
            view = new LanApi.View(credential.origin().host, "stopped", "", false, null, false, false, Collections.emptyList());
        }
        ui.showPlayback(view, note, busy, this::refresh, this::command, ui::showQueue);
    }

    void forget() {
        stop(); int attempt = epoch;
        worker.execute(() -> {
            try {
                store.clear();
                deliver(attempt, () -> {
                    credential = null; api = null; current = null; selected = null; instance = null; evidence = null;
                    queue = Collections.emptyList(); note = null; retryNotBefore = 0; ui.disconnected("");
                });
            } catch (Exception ex) { deliver(attempt, () -> { note = "Could not remove the saved pairing. Try again."; render(); }); }
        });
    }

    void stop() {
        advance(); retryGeneration = 0; main.removeCallbacksAndMessages(null); evidence = null;
        if (commandPending) note = "The playback action wasn’t confirmed. It was not resent.";
        commandPending = false; acceptedRevision = null;
        busy = false; offline = true;
    }

    void destroy() { closed = true; stop(); }
    private void schedule(long delay) { main.removeCallbacks(tick); main.postDelayed(tick, delay); }
    private void deliver(int attempt, Runnable update) { main.post(() -> { if (attempt == epoch && ui.active() && !closed) update.run(); }); }
}
