package app.cassist.android;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.annotation.SuppressLint;
import android.content.pm.PackageManager;
import android.content.res.ColorStateList;
import android.content.res.Configuration;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.StateListDrawable;
import android.net.Uri;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.text.Editable;
import android.text.InputFilter;
import android.text.TextWatcher;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Objects;

public final class MainActivity extends Activity {
    private static final int BACK = 0xff101820, CARD = 0xff192630, EDGE = 0xff405663;
    private static final int TEXT = 0xfff3f5f4, MUTED = 0xffadbec9, LIME = 0xffdaf783;
    private static final int CYAN = 0xff8de8dd, AMBER = 0xffffd18a, CORAL = 0xffffb0a9;
    static final String LOCAL_PERMISSION = "android.permission.ACCESS_LOCAL_NETWORK";
    static final String SERVICE_TYPE = "_cassist._tcp.";
    private final Handler main = new Handler(Looper.getMainLooper());
    private final LinkedHashMap<String, NsdServiceInfo> nearby = new LinkedHashMap<>();
    private NsdManager.DiscoveryListener search;
    private int resolveEpoch;
    private Controller controller;
    private LinearLayout root, body, footer, content;
    private ScrollView scrolling;
    private TextView heading;
    private String statusAnnounced;
    private String recoverFocusTag;
    private boolean started, discovery, searching, discoveryDenied, discoveryFailed, restoredAccess, playingScreen, queueScreen, resolving, pairingInFlight;
    private String discoveryNotice = "";
    private LanApi.View player;
    private String playbackNote;
    private boolean playbackBusy;
    private TextView position;
    private LinearLayout results;

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        controller = new Controller(this);
    }

    @Override protected void onStart() {
        super.onStart(); started = true;
        if (lanDenied()) showPermission();
        else if (!restoredAccess || playingScreen || pairingInFlight) controller.start();
        else if (discovery) findEngines();
        restoredAccess = !lanDenied();
    }

    @Override protected void onStop() {
        started = false; resolving = false; resolveEpoch++; stopSearch(); controller.stop(); super.onStop();
    }

    @Override protected void onDestroy() { controller.destroy(); super.onDestroy(); }

    @Override public void onBackPressed() {
        if (queueScreen) { queueScreen = false; player = null; controller.render(); }
        else if (pairingInFlight) {
            controller.stop();
            disconnected("Pairing was interrupted. If a grant may have been sent, ask the engine operator to revoke it before using new details.");
        } else if (!playingScreen && !discovery && !lanDenied()) findEngines();
        else super.onBackPressed();
    }

    boolean active() { return started && !isFinishing(); }

    boolean lanDenied() {
        return Build.VERSION.SDK_INT >= 37 && getApplicationInfo().targetSdkVersion >= 37
                && checkSelfPermission(LOCAL_PERMISSION) != PackageManager.PERMISSION_GRANTED;
    }

    @Override public void onRequestPermissionsResult(int code, String[] permissions, int[] grants) {
        super.onRequestPermissionsResult(code, permissions, grants);
        if (code == 11) {
            if (lanDenied()) showPermission();
            else { restoredAccess = true; controller.start(); }
        }
    }

    private void settings() { startActivity(new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:" + getPackageName()))); }

    void showPermission() {
        stopSearch(); discovery = false; playingScreen = false; queueScreen = false;
        screen("01 / LOCAL CONNECTION", "Local network access is off", "Android controls access to engines on your local network.");
        card("Local connection blocked", "Search and manual entry both need local network access.", AMBER);
        action(body, "Allow local network access", true, true, () -> requestPermissions(new String[]{LOCAL_PERMISSION}, 11));
        action(body, "Open Android settings", false, true, this::settings);
        foot("No account or internet required.");
    }

    void findEngines() {
        if (lanDenied()) { showPermission(); return; }
        stopSearch(); pairingInFlight = false; discovery = true; playingScreen = false; queueScreen = false; searching = true;
        discoveryDenied = false; discoveryFailed = false; nearby.clear(); showDiscovery();
        NsdManager manager = getSystemService(NsdManager.class);
        NsdManager.DiscoveryListener listener = new NsdManager.DiscoveryListener() {
            @Override public void onDiscoveryStarted(String type) {}
            @Override public void onDiscoveryStopped(String type) {}
            @Override public void onStopDiscoveryFailed(String type, int error) {}
            @Override public void onStartDiscoveryFailed(String type, int error) { main.post(() -> failure(false)); }
            private void failure(boolean denied) {
                if (search != this) return;
                discoveryFailure(denied);
            }
            @Override public void onServiceFound(NsdServiceInfo info) {
                main.post(() -> {
                    if (search != this || !discovery || nearby.size() >= 16) return;
                    boolean first = nearby.isEmpty();
                    nearby.putIfAbsent(info.getServiceName(), info);
                    if (first) showDiscovery(); else populateResults();
                });
            }
            @Override public void onServiceLost(NsdServiceInfo info) {
                main.post(() -> {
                    if (search == this && nearby.remove(info.getServiceName()) != null) {
                        if (nearby.isEmpty()) showDiscovery(); else populateResults();
                    }
                });
            }
        };
        search = listener;
        try { manager.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener); }
        catch (SecurityException ex) { discoveryFailure(true); }
        catch (RuntimeException ex) { discoveryFailure(false); }
        main.postDelayed(() -> {
            if (search == listener) {
                stopSearch(); searching = false;
                if (nearby.isEmpty()) showDiscovery();
            }
        }, 5000);
    }

    void discoveryFailure(boolean denied) {
        stopSearch(); searching = false; discoveryDenied = denied; discoveryFailed = !denied; showDiscovery();
    }

    void stopSearch() {
        NsdManager.DiscoveryListener old = search; search = null;
        if (old != null) {
            try { getSystemService(NsdManager.class).stopServiceDiscovery(old); }
            catch (RuntimeException ignored) { /* Already stopped or denied. */ }
        }
    }

    private void showDiscovery() {
        if (lanDenied()) { showPermission(); return; }
        if (!nearby.isEmpty()) {
            screen("01 / LOCAL CONNECTION", "Find your Cast Assist engine", "Choose the engine that sends audio to your speakers.");
            results = new LinearLayout(this); results.setOrientation(LinearLayout.VERTICAL); body.addView(results);
            populateResults();
        } else if (searching) {
            screen("01 / LOCAL CONNECTION", "Finding engines on your network", "Looking for Cast Assist engines on the same local network.");
            card("Searching nearby…", "You can enter an address now.", CYAN);
        } else if (discoveryDenied) {
            screen("01 / LOCAL CONNECTION", "Can’t search for nearby engines", "Nearby discovery isn’t allowed, but you can try a direct address.");
            card("Connect by address", "Use the pairing details from your engine operator.", CYAN);
            action(body, "Manage discovery access", false, true, this::settings);
        } else if (discoveryFailed) {
            screen("01 / LOCAL CONNECTION", "Nearby search unavailable", "Android could not start discovery. Local connections may still work.");
            card("Connect by address", "Use the pairing details from your engine operator.", CYAN);
            action(body, "Search again", false, true, this::findEngines);
        } else {
            screen("01 / LOCAL CONNECTION", "No engines found nearby", "Check that your phone and engine are on the same local network.");
            card("Discovery can be blocked", "You can connect without discovery.", CYAN);
            action(body, "Search again", true, true, this::findEngines);
        }
        if (!discoveryNotice.isEmpty()) card("Local connection", discoveryNotice, AMBER);
        action(body, "Enter engine address", discoveryDenied || discoveryFailed, true, () -> showPair(""));
        foot("No account or internet required.");
    }

    private void populateResults() {
        if (results == null) return;
        results.removeAllViews();
        add(results, label("NEARBY · " + nearby.size() + " FOUND", CYAN), 0);
        for (String name : nearby.keySet()) {
            String shown = cleanLabel(name);
            action(results, shown + "\nUnverified discovery name", false, true, () -> resolveHint(nearby.get(name), shown));
        }
    }

    @SuppressWarnings("deprecation")
    private void resolveHint(NsdServiceInfo info, String name) {
        if (info == null || resolving || !discovery) return;
        resolving = true;
        int attempt = ++resolveEpoch;
        Runnable timeout = () -> {
            if (resolving && attempt == resolveEpoch) { resolving = false; if (active() && discovery) showPair(name); }
        };
        main.postDelayed(timeout, 1500);
        try {
            getSystemService(NsdManager.class).resolveService(info, new NsdManager.ResolveListener() {
                @Override public void onResolveFailed(NsdServiceInfo ignored, int code) { main.post(timeout); }
                @Override public void onServiceResolved(NsdServiceInfo service) {
                    main.post(() -> {
                        if (!resolving || attempt != resolveEpoch) return;
                        resolving = false;
                        if (!active() || !discovery) return;
                        String address = "";
                        var host = service.getHost();
                        if (host != null && Trust.local(host) && service.getPort() > 0) {
                            String ip = host.getAddress().length == 16 ? "[" + Trust.ipv6(host.getAddress()) + "]" : host.getHostAddress();
                            address = "https://" + ip + (service.getPort() == 443 ? "" : ":" + service.getPort());
                        }
                        showPair(name, address);
                    });
                }
            });
        } catch (RuntimeException ex) { timeout.run(); }
    }

    private static String cleanLabel(String value) {
        String clipped = value.substring(0, Math.min(value.length(), 120));
        return clipped.replaceAll("[\\p{Cc}\\p{Cf}]", "�");
    }

    void showPair(String hint) { showPair(hint, ""); }
    private void showPair(String hint, String addressHint) { pairForm(hint, "", null, "", addressHint); }

    private void pairForm(String hint, String notice, Trust.Origin locked, String lockedPin, String addressHint) {
        if (lanDenied()) { showPermission(); return; }
        resolving = false; resolveEpoch++; stopSearch(); pairingInFlight = false; discovery = false; playingScreen = false; queueScreen = false;
        screen("01 / LOCAL CONNECTION", "Pair this phone with an engine", "Get a set of pairing details directly from your engine operator.");
        if (!hint.isEmpty()) add(body, type("Discovered as " + hint + " · Unverified", 13, AMBER, false), 6);
        if (!notice.isEmpty()) card("Pairing needs attention", notice, AMBER);
        EditText envelope = field("Operator pairing details (JSON)", "Paste trusted pairing details", true, 1024);
        EditText origin = field("Local HTTPS address", "Address issued by operator", false, 300);
        if (locked != null) origin.setText(locked.text);
        else if (!addressHint.isEmpty()) origin.setText(addressHint);
        TextView fingerprint = type(locked == null ? "Engine key fingerprint: available after import"
                : "Engine key fingerprint (SHA-256):\n" + lockedPin, 14, MUTED, false);
        TextView error = type("", 14, CORAL, false); error.setVisibility(View.GONE);
        error.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE); add(body, error, 4);
        add(body, fingerprint, 8);
        card("We’ll verify the engine first", "We’ll send the one-use grant only if the address and key match the trusted details.", CYAN);
        final Trust.Envelope[] imported = {null};
        Button verify = action(footer, "Verify & pair", true, false, () -> {
            Trust.Envelope details = imported[0];
            if (details == null || !origin.getText().toString().equals(details.origin.text)) return;
            envelope.getText().clear(); controller.pair(details, hint);
        });
        Runnable validate = () -> {
            boolean valid = imported[0] != null && origin.getText().toString().equals(imported[0].origin.text);
            verify.setEnabled(valid);
            String value = origin.getText().toString();
            boolean canonical = value.isEmpty();
            if (!canonical) {
                try { Trust.Origin.parse(value); canonical = true; }
                catch (IllegalArgumentException invalid) { /* Keep the inline instruction. */ }
            }
            if (!canonical || (imported[0] != null && !valid))
                error(error, "Use the exact HTTPS address issued by your operator.");
            else if (imported[0] != null || envelope.getText().length() == 0) error(error, "");
        };
        watch(origin, validate);
        watch(envelope, () -> {
            imported[0] = null;
            if (envelope.length() == 0) { validate.run(); return; }
            try {
                Trust.Envelope value = Trust.Envelope.parse(envelope.getText().toString());
                if (locked != null && (!locked.text.equals(value.origin.text) || !lockedPin.equals(value.pin))) {
                    error(error, "A different origin or key needs new pairing details. Go back to change engines.");
                } else {
                    imported[0] = value;
                    fingerprint.setText("Engine key fingerprint (SHA-256):\n" + value.pin);
                    if (origin.length() == 0 || origin.getText().toString().equals(addressHint)) origin.setText(value.origin.text);
                }
            } catch (Exception ex) { error(error, "Paste the complete pairing details issued by your operator."); }
            validate.run();
        });
        action(body, "Back to engines", false, true, this::findEngines);
        foot("No account or internet required.");
        if (!notice.isEmpty()) focusHeading();
    }

    void pairWaiting() {
        pairingInFlight = true;
        screen("01 / LOCAL CONNECTION", "Verifying the engine", "Checking the operator’s key before sending the grant.");
        card("Pairing in progress", "Keep this screen open to finish pairing.", CYAN);
    }

    void pairError(String hint, String message, Trust.Envelope details, boolean mismatch) {
        pairingInFlight = false;
        if (mismatch) {
            screen("01 / LOCAL CONNECTION", "Can’t verify this engine", "The presented TLS identity does not match the operator’s pairing details.");
            card("Pairing blocked · Grant not sent on the failed connection", "A different address or key needs new pairing details.", CORAL);
            add(body, type(details.origin.text, 14, MUTED, false), 10);
            action(body, "Verify same address again", true, true, () -> controller.pair(details, hint));
            action(body, "Back to engines", false, true, this::findEngines);
            focusHeading();
        } else pairForm(hint, message, details.origin, details.pin, "");
    }

    void showPlayback(LanApi.View view, String note, boolean busy, Runnable refresh, Runnable playPause, Runnable queue) {
        if (playingScreen && queueScreen && (view == null || view.state().startsWith("last-"))) queueScreen = false;
        if (playingScreen && queueScreen) return;
        pairingInFlight = false;
        if (playingScreen && player != null && view != null && Objects.equals(playbackNote, note) && busy == playbackBusy
                && view.state().equals(player.state()) && Objects.equals(view.title(), player.title())
                && view.engine().equals(player.engine()) && view.observed() == player.observed()
                && view.control() == player.control() && view.temporarilyUnavailable() == player.temporarilyUnavailable()
                && view.queue().equals(player.queue()) && (view.seconds() == null) == (player.seconds() == null)) {
            Long previousSeconds = player.seconds();
            player = view;
            if (position != null && view.seconds() != null && !view.seconds().equals(previousSeconds)) updatePosition(view.seconds());
            return;
        }
        View previousFocus = playingScreen ? getCurrentFocus() : null;
        Object focusTag = previousFocus == null ? null : previousFocus.getTag();
        if (focusTag instanceof String) recoverFocusTag = (String) focusTag;
        int scrollY = playingScreen && scrolling != null ? scrolling.getScrollY() : 0;
        stopSearch(); playingScreen = true; discovery = false; player = view; playbackNote = note; playbackBusy = busy;
        position = null;
        boolean stale = view != null && view.state().startsWith("last-");
        boolean split = view != null && !view.state().equals("stopped") && widePlayback();
        screen("02 / LOCAL PLAYBACK", "Now playing", view == null ? null : view.engine(), split);
        if (view == null) {
            if (busy) card("Checking playback…", "Getting a current session snapshot from the engine.", CYAN);
            else card("Playback unavailable", "A current engine snapshot is not available.", AMBER);
        } else if (view.state().equals("stopped")) {
            card("Nothing playing", "This engine reported no active session visible to this phone.", CYAN);
        } else {
            if (stale) add(body, label("LAST OBSERVED SESSION SNAPSHOT", MUTED), 0);
            LinearLayout media = new LinearLayout(this); media.setGravity(Gravity.CENTER_VERTICAL);
            SignalBadge badge = new SignalBadge(false); media.addView(badge, new LinearLayout.LayoutParams(dp(64), dp(64)));
            LinearLayout.LayoutParams info = new LinearLayout.LayoutParams(0, -2, 1); info.setMargins(dp(12), 0, 0, 0);
            TextView title = type(view.title(), 23, TEXT, true); media.addView(title, info); add(body, media, 14);
            if (!stale) {
                add(body, type(view.observed() ? "• Programme playback observed" : "Playback evidence unavailable or stale", 15,
                        view.observed() ? CYAN : AMBER, true), 12);
                if (split) rightColumn();
                if (view.observed() && view.seconds() != null) {
                    add(body, label("LAST OBSERVED POSITION", CYAN), 12);
                    position = type(time(view.seconds()), 17, TEXT, false);
                    updatePosition(view.seconds()); add(body, position, 0);
                }
            }
        }
        if (stale && split) rightColumn();
        if (note != null && !note.isEmpty()) card("Playback status", note, AMBER);
        if (view != null && (view.control() || view.temporarilyUnavailable())) {
            String actionName = view.state().endsWith("playing") ? "Pause" : "Play";
            action(body, actionName + (busy ? " pending" : stale || view.temporarilyUnavailable() ? " unavailable" : ""), true,
                    !stale && !busy && view.control(), playPause).setTag("play-pause");
        }
        if (view != null && view.temporarilyUnavailable())
            add(body, type("Engine session control is temporarily unavailable.", 14, AMBER, false), 8);
        if (view != null && !stale && !view.queue().isEmpty()) action(body, "View queue", false, !busy, queue);
        if (!busy) action(body, stale || view == null ? "Reconnect & refresh" : "Refresh", stale || view == null, true, refresh);
        if (controller != null && !busy) action(body, "Forget this engine", false, true, this::confirmForget);
        foot("Controls apply to the engine session. No account or internet required.");
        if (scrollY != 0) scrolling.post(() -> scrolling.scrollTo(0, scrollY));
        if (recoverFocusTag != null) {
            View replacement = root.findViewWithTag(recoverFocusTag);
            if (replacement != null && replacement.isEnabled()) {
                replacement.requestFocus(); recoverFocusTag = null;
            } else if (!busy) { focusHeading(); recoverFocusTag = null; }
        }
        if (note != null && !note.equals(statusAnnounced)) {
            root.announceForAccessibility(note);
            statusAnnounced = note;
        } else if (note == null) statusAnnounced = null;
    }

    private void updatePosition(long seconds) {
        position.setText(time(seconds));
        position.setContentDescription("Last observed position: " + seconds / 60 + " minutes, " + seconds % 60 + " seconds");
    }

    private boolean widePlayback() {
        Configuration config = getResources().getConfiguration();
        return config.orientation == Configuration.ORIENTATION_LANDSCAPE && config.screenWidthDp >= 600
                && config.fontScale <= 1.2f;
    }

    private void rightColumn() {
        View divider = new View(this);
        divider.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        divider.setBackgroundColor(EDGE);
        LinearLayout.LayoutParams line = new LinearLayout.LayoutParams(dp(1), -1);
        line.setMargins(dp(18), 0, dp(18), 0); content.addView(divider, line);
        body = new LinearLayout(this); body.setOrientation(LinearLayout.VERTICAL);
        content.addView(body, new LinearLayout.LayoutParams(0, -2, 1));
    }

    private void focusHeading() {
        heading.setFocusableInTouchMode(true);
        heading.requestFocus();
    }

    private void confirmForget() {
        new AlertDialog.Builder(this).setTitle("Forget this engine?")
                .setMessage("This removes the pairing from this phone. It does not revoke it at the engine or stop playback.")
                .setNegativeButton("Keep engine", null).setPositiveButton("Forget engine", (d, which) -> controller.forget()).show();
    }

    void showQueue() {
        if (player == null || player.state().startsWith("last-")) return;
        queueScreen = true;
        screen("02 / LOCAL PLAYBACK", "Session queue", "Read-only snapshot. Go back to check for changes.");
        for (String item : player.queue()) add(body, type(item, 16, TEXT, false), 7);
        action(body, "Back to now playing", false, true, () -> {
            queueScreen = false; player = null; controller.render();
        });
    }

    void pickSession(List<String> ids, java.util.function.Consumer<String> select) {
        playingScreen = true; discovery = false; player = null; queueScreen = false;
        screen("02 / LOCAL PLAYBACK", "Choose a session", "More than one session is visible. Select the session before sending a command.");
        for (String id : ids) action(body, "Session " + id, false, true, () -> select.accept(id));
        action(body, "Forget this engine", false, true, this::confirmForget);
    }

    void disconnected(String message) { discoveryNotice = message; findEngines(); }

    private static String time(long seconds) {
        return String.format(Locale.ROOT, "%d:%02d", seconds / 60, seconds % 60);
    }

    private void screen(String section, String title, String subtitle) { screen(section, title, subtitle, false); }

    @SuppressLint("NewApi") // The insets callback is installed only on API 30+.
    private void screen(String section, String title, String subtitle, boolean split) {
        root = new LinearLayout(this); root.setOrientation(LinearLayout.VERTICAL); root.setBackgroundColor(BACK);
        if (Build.VERSION.SDK_INT >= 30) root.setOnApplyWindowInsetsListener((v, insets) -> {
            var area = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout() | WindowInsets.Type.ime());
            v.setPadding(area.left, area.top, area.right, area.bottom);
            return insets;
        });
        else root.setFitsSystemWindows(true);
        scrolling = new ScrollView(this); scrolling.setFillViewport(true); scrolling.setClipToPadding(false);
        root.addView(scrolling, new LinearLayout.LayoutParams(-1, 0, 1));
        LinearLayout column = new LinearLayout(this); column.setOrientation(LinearLayout.VERTICAL);
        column.setPadding(dp(20), dp(10), dp(20), dp(16)); scrolling.addView(column);
        footer = new LinearLayout(this); footer.setOrientation(LinearLayout.VERTICAL);
        footer.setPadding(dp(20), 0, dp(20), dp(8)); root.addView(footer);
        LinearLayout header = new LinearLayout(this); header.setGravity(Gravity.CENTER_VERTICAL);
        header.addView(new SignalBadge(true), new LinearLayout.LayoutParams(dp(36), dp(36)));
        TextView brand = type("Cast Assist", 17, TEXT, true);
        LinearLayout.LayoutParams brandParams = new LinearLayout.LayoutParams(0, -2, 1); brandParams.setMargins(dp(10), 0, dp(10), 0);
        header.addView(brand, brandParams); header.addView(label("LAN ONLY", CYAN)); add(column, header, 0);
        content = new LinearLayout(this); content.setOrientation(split ? LinearLayout.HORIZONTAL : LinearLayout.VERTICAL);
        add(column, content, split ? 10 : 22);
        body = new LinearLayout(this); body.setOrientation(LinearLayout.VERTICAL);
        content.addView(body, split ? new LinearLayout.LayoutParams(0, -2, 1) : new LinearLayout.LayoutParams(-1, -2));
        add(body, label(section, LIME), 0);
        heading = type(title, 30, TEXT, true); heading.setAccessibilityHeading(true); add(body, heading, 4);
        if (subtitle != null) add(body, type(subtitle, 15, MUTED, false), 6);
        setContentView(root); root.requestApplyInsets();
    }

    private void card(String title, String contents, int color) {
        LinearLayout card = new LinearLayout(this); card.setOrientation(LinearLayout.VERTICAL);
        card.setPadding(dp(14), dp(13), dp(14), dp(13)); card.setBackground(shape(CARD, EDGE));
        add(card, type(title, 16, color, true), 0); add(card, type(contents, 14, MUTED, false), 3);
        add(body, card, 15);
    }

    private void foot(String value) {
        TextView note = type(value, 12, MUTED, false);
        note.setPadding(0, dp(10), 0, dp(12)); add(body, note, 13);
    }

    private EditText field(String label, String hint, boolean secret, int max) {
        EditText input = new EditText(this); input.setId(View.generateViewId()); input.setSaveEnabled(false);
        input.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS);
        input.setImportantForContentCapture(View.IMPORTANT_FOR_CONTENT_CAPTURE_NO_EXCLUDE_DESCENDANTS);
        input.setImeOptions(android.view.inputmethod.EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        input.setInputType(InputType.TYPE_CLASS_TEXT | (secret ? InputType.TYPE_TEXT_VARIATION_PASSWORD : InputType.TYPE_TEXT_VARIATION_URI));
        input.setSingleLine(true); input.setHint(hint); input.setTextSize(14); input.setMinimumHeight(dp(48));
        input.setTextColor(TEXT); input.setHintTextColor(MUTED); input.setPadding(dp(12), dp(8), dp(12), dp(8));
        input.setFilters(new InputFilter[]{(source, start, end, destination, replaceStart, replaceEnd) ->
                destination.length() - (replaceEnd - replaceStart) + (end - start) > max ? "" : null}); input.setBackground(focusBackground(false));
        TextView name = type(label, 14, TEXT, true); name.setLabelFor(input.getId()); add(body, name, 11); add(body, input, 3);
        return input;
    }

    private static void watch(EditText field, Runnable changed) {
        field.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) { changed.run(); }
            @Override public void afterTextChanged(Editable s) {}
        });
    }

    private static void error(TextView error, String message) {
        if (message.contentEquals(error.getText())) return;
        error.setText(message); error.setVisibility(message.isEmpty() ? View.GONE : View.VISIBLE);
    }

    private Button action(LinearLayout parent, String value, boolean primary, boolean enabled, Runnable run) {
        Button b = new Button(this); b.setAllCaps(false); b.setText(value); b.setTextSize(15);
        b.setTypeface(Typeface.DEFAULT, Typeface.BOLD); b.setMinHeight(dp(48)); b.setMinimumHeight(dp(48));
        b.setGravity(Gravity.CENTER_VERTICAL | Gravity.START); b.setPadding(dp(16), dp(8), dp(16), dp(8));
        b.setBackground(focusBackground(primary)); b.setTextColor(new ColorStateList(new int[][]{{-android.R.attr.state_enabled}, {}},
                new int[]{MUTED, primary ? 0xff172008 : TEXT}));
        b.setTag(value); b.setEnabled(enabled); b.setOnClickListener(v -> run.run()); add(parent, b, 10); return b;
    }

    private StateListDrawable focusBackground(boolean primary) {
        StateListDrawable states = new StateListDrawable();
        states.addState(new int[]{-android.R.attr.state_enabled}, shape(CARD, EDGE));
        states.addState(new int[]{android.R.attr.state_focused}, shape(primary ? LIME : CARD, CYAN, 3));
        states.addState(new int[]{android.R.attr.state_pressed}, shape(primary ? CYAN : EDGE, CYAN));
        states.addState(new int[]{}, shape(primary ? LIME : CARD, primary ? LIME : 0xff738b98));
        return states;
    }

    private GradientDrawable shape(int fill, int border) { return shape(fill, border, 1); }
    private GradientDrawable shape(int fill, int border, int width) {
        GradientDrawable d = new GradientDrawable(); d.setColor(fill); d.setCornerRadius(dp(13)); d.setStroke(dp(width), border); return d;
    }

    private TextView label(String text, int color) {
        TextView view = type(text, 11, color, true); view.setTypeface(Typeface.MONOSPACE, Typeface.BOLD); view.setLetterSpacing(.10f); return view;
    }

    private TextView type(String text, int sp, int color, boolean bold) {
        TextView view = new TextView(this); view.setText(text); view.setTextSize(sp); view.setTextColor(color);
        if (bold) view.setTypeface(Typeface.DEFAULT, Typeface.BOLD);
        return view;
    }

    private void add(LinearLayout parent, View child, int top) {
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(-1, -2); p.topMargin = dp(top); parent.addView(child, p);
    }

    private int dp(int value) { return Math.round(value * getResources().getDisplayMetrics().density); }

    private final class SignalBadge extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final boolean brand;
        SignalBadge(boolean brand) {
            super(MainActivity.this); this.brand = brand; setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        }
        @Override protected void onDraw(Canvas canvas) {
            float w = getWidth(), h = getHeight();
            paint.setColor(brand ? LIME : 0xff253e49); float r = dp(11);
            canvas.drawRoundRect(0, 0, w, h, r, r, paint);
            paint.setColor(brand ? 0xff172008 : CYAN); paint.setStrokeWidth(dp(2)); paint.setStrokeCap(Paint.Cap.ROUND);
            for (int i = -2; i <= 2; i++) {
                float x = w / 2 + i * w / 8, height = h * (.28f - .085f * Math.abs(i));
                canvas.drawLine(x, h / 2 - height, x, h / 2 + height, paint);
            }
        }
    }
}
