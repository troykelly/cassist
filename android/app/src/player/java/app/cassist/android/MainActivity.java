package app.cassist.android;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.Point;
import android.os.Build;
import android.os.Bundle;
import android.os.SystemClock;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.accessibility.AccessibilityManager;
import android.widget.AdapterView;
import android.widget.TextView;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.charset.StandardCharsets;
import java.time.Instant;
import java.time.ZoneId;
import java.time.format.DateTimeFormatter;
import java.time.format.FormatStyle;
import java.util.HashMap;
import java.util.Map;

/** The window of the app. It chooses the screen; {@link Home} holds the state. */
public class MainActivity extends Activity {
    private Home home;
    private Object screen;
    private String shown;
    private OnBackInvokedCallback back;
    private final Steady steady = new Steady();

    Home home() { return ((CassistApp) getApplication()).home(); }
    /** The screens show something private. */
    boolean secret() { return true; }
    void place(int layout) { setContentView(layout); }
    /** Each part of a screen that has the first line of the app passes here once. */
    void header(View root) { }

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        // The screens show an address, a code and what somebody listens to. Test builds hold only
        // made-up data and can be photographed.
        if (secret() && (getApplicationInfo().flags & ApplicationInfo.FLAG_DEBUGGABLE) == 0)
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        // The theme says so too, but Android can keep the old colour when the theme changes while the app runs.
        boolean light = (getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK) != Configuration.UI_MODE_NIGHT_YES;
        int bars = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
        getWindow().getDecorView().getWindowInsetsController().setSystemBarsAppearance(light ? bars : 0, bars);
        getWindow().getDecorView().getViewTreeObserver().addOnGlobalLayoutListener(() -> {
            var places = new HashMap<View, Point>();
            places(findViewById(android.R.id.content), 0, 0, places);
            steady.places(places, SystemClock.uptimeMillis());
        });
        home = home();
        home.answerMillis = getSystemService(AccessibilityManager.class).getRecommendedTimeoutMillis(10_000,
                AccessibilityManager.FLAG_CONTENT_TEXT);
        render();
    }

    /** The rows of a list are left out: they move when somebody scrolls. {@link BrowseScreen} tells when they change. */
    private static void places(View view, int x, int y, Map<View, Point> places) {
        if (view.getVisibility() != View.VISIBLE) return;
        var place = new Point(x + view.getLeft(), y + view.getTop());
        if (view.isClickable()) places.put(view, place);
        if (view instanceof ViewGroup group && !(view instanceof AdapterView))
            for (int i = 0; i < group.getChildCount(); i++) places(group.getChildAt(i), place.x, place.y, places);
    }

    @Override public boolean dispatchTouchEvent(MotionEvent event) {
        return steady.drops(event.getActionMasked() == MotionEvent.ACTION_DOWN, event.getEventTime()) || super.dispatchTouchEvent(event);
    }

    @Override protected void onStart() {
        super.onStart();
        home.show(this, this::render);
        render();
        if (screen instanceof PlayingScreen playing) playing.visible(true);
    }

    @Override protected void onDestroy() {
        if (screen instanceof StartScreen starting) starting.leave();
        super.onDestroy();
    }

    @Override public void onRequestPermissionsResult(int request, String[] names, int[] results) {
        super.onRequestPermissionsResult(request, names, results);
        home.start().camera(results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED ? Start.Camera.ALLOWED : Start.Camera.REFUSED);
    }

    @Override protected void onStop() {
        if (screen instanceof StartScreen starting) starting.rest();
        if (screen instanceof PlayingScreen playing) playing.visible(false);
        // A rotation must not cost the connection.
        home.hide(this, isChangingConfigurations());
        super.onStop();
    }

    /** Android 12 only: later versions use handleBack(). */
    @SuppressLint("GestureBackNavigation")
    @Override @SuppressWarnings("deprecation") public void onBackPressed() {
        if (home.canGoBack()) home.back(); else super.onBackPressed();
    }

    private void handleBack() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return;
        boolean wanted = home.canGoBack();
        if (wanted == (back != null)) return;
        if (wanted) {
            back = home::back;
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, back);
        } else {
            getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(back);
            back = null;
        }
    }

    private void render() {
        handleBack();
        var stored = home.stored();
        var view = home.view();
        if (stored == null) { message("loading", R.string.app_name, R.string.loading); return; }
        if (home.pairing() || home.page == Home.Page.PAIR && home.starting()) { start(); return; }
        if (stored.state() == PairingFile.State.UNAVAILABLE) {
            var screen = message("unavailable", R.string.unreadable_title, R.string.store_unavailable_text);
            if (screen != null) screen.primary(R.string.try_again, home::reload);
            return;
        }
        if (home.undone == Home.Undone.REMOVE) {
            var screen = message("undone", R.string.remove_failed_title, R.string.remove_failed);
            if (screen != null) screen.primary(R.string.try_again, home::remove)
                    .other(R.string.go_on, () -> { home.undone = null; home.go(Home.Page.PLAYER); });
            return;
        }
        if (home.pairedAgain) {
            var screen = message("again", R.string.paired_again_title, R.string.paired_again_text);
            if (screen != null) screen.primary(R.string.done, () -> { home.pairedAgain = false; home.go(Home.Page.PLAYER); });
            return;
        }
        if (stored.state() == PairingFile.State.UNREADABLE) {
            var screen = message("unreadable", R.string.unreadable_title, R.string.unreadable_text);
            if (screen != null) screen.primary(R.string.try_again, home::reload).other(R.string.remove_all, home::remove);
            return;
        }
        if (stored.attemptOpen() && !home.leftoverLater) {
            boolean undone = home.undone == Home.Undone.DONE;
            var screen = message("leftover", R.string.leftover_title, undone ? R.string.leftover_not_saved : R.string.leftover_text);
            if (screen == null) return;
            screen.primary(undone ? R.string.try_again : R.string.done, () -> { home.problem = null; home.page = Home.Page.PLAYER; home.leftoverDone(); });
            screen.other(R.string.later, () -> { home.leftoverLater = true; home.go(Home.Page.PLAYER); });
            return;
        }
        if (home.page == Home.Page.PRIVACY) {
            var screen = message("privacy", R.string.privacy_title, R.string.privacy_text);
            if (screen == null) return;
            findViewById(R.id.reach).setVisibility(View.INVISIBLE); // The text says it more exactly.
            screen.primary(R.string.back, home::back);
            return;
        }
        if (home.page == Home.Page.ABOUT) {
            if (!fresh("about", R.layout.message, R.string.about_title)) return;
            var page = new MessageScreen(findViewById(android.R.id.content), R.string.about_title, getString(R.string.about_text, version()))
                    .primary(R.string.back, home::back)
                    .other(R.string.privacy_title, () -> home.go(Home.Page.PRIVACY))
                    .other(R.string.licences_title, () -> home.go(Home.Page.LICENCES));
            // For whoever has no Cassist, such as the reviewers of Google Play. A paired app has the real one.
            if (view == null) page.other(R.string.simulation_open, () -> home.go(Home.Page.SIMULATION));
            screen = page;
            findViewById(R.id.reach).setVisibility(View.INVISIBLE);
            return;
        }
        if (home.page == Home.Page.LICENCES) {
            var screen = message("licences", R.string.licences_title, R.string.licences_text);
            if (screen == null) return;
            findViewById(R.id.reach).setVisibility(View.INVISIBLE);
            this.<TextView>findViewById(R.id.text).append("\n\n" + licence());
            screen.primary(R.string.back, home::back);
            return;
        }
        if (view == null && home.page == Home.Page.SIMULATION) {
            var screen = message("simulation", R.string.simulation_title, R.string.simulation_text);
            if (screen == null) return;
            findViewById(R.id.reach).setVisibility(View.INVISIBLE); // "LAN only" is not about a simulation.
            screen.primary(R.string.simulation_start, () -> {
                home.go(Home.Page.PLAYER);
                startActivity(new Intent(this, SimulatedPlayerActivity.class));
            }).other(R.string.back, home::back);
            return;
        }
        if (view == null) {
            start();
            return;
        }
        switch (home.page) {
            case OPTIONS -> options(stored.pairing());
            case REMOVE -> {
                var screen = message("remove", R.string.remove_title, R.string.remove_text);
                if (screen != null) screen.primary(R.string.keep, home::back).other(R.string.remove, home::remove);
            }
            default -> player(view);
        }
    }

    private String version() {
        try { return getPackageManager().getPackageInfo(getPackageName(), 0).versionName; }
        catch (PackageManager.NameNotFoundException never) { throw new IllegalStateException(never); }
    }

    private String licence() {
        try (var file = getResources().openRawResource(R.raw.apache_2_0)) {
            var text = new ByteArrayOutputStream();
            var part = new byte[4096];
            for (int count; (count = file.read(part)) >= 0;) text.write(part, 0, count); // readAllBytes() is not on Android 12.
            return new String(text.toByteArray(), StandardCharsets.UTF_8);
        }
        catch (IOException broken) { throw new UncheckedIOException(broken); }
    }

    private void player(PlayerView view) {
        int title = 0, text = 0;
        boolean again = false, renew = false;
        if (!home.retrying()) switch (view.access()) {
            case EXPIRED -> { title = R.string.expired_title; text = R.string.expired_text; renew = true; }
            case REMOVED -> { title = R.string.removed_title; text = R.string.removed_text; renew = true; }
            case NOT_CONFIRMED -> { title = R.string.not_confirmed_title; text = R.string.not_confirmed_text; again = true; }
            case UPDATE_NEEDED -> { title = R.string.update_title; text = R.string.update_text; again = true; }
            case NO_ANSWER -> { title = R.string.no_answer_title; text = R.string.no_answer_text; again = true; }
            case CONNECTING, WAITING, LIVE -> {
                if (home.withoutNetwork() && view.snapshot() == null) {
                    title = R.string.no_network_title;
                    text = R.string.no_network_text;
                    again = true;
                }
            }
        }
        if (title != 0) {
            var screen = message("problem " + view.access() + again, title, text);
            if (screen == null) return;
            if (again) screen.primary(R.string.try_again, home::retry).other(R.string.pair_again, () -> home.go(Home.Page.PAIR));
            if (renew) screen.primary(R.string.pair_again, () -> home.go(Home.Page.PAIR));
            screen.other(R.string.options, () -> home.go(Home.Page.OPTIONS));
        } else if (home.page == Home.Page.BROWSE) {
            if (fresh("browse", R.layout.browse, R.string.library)) screen = new BrowseScreen(findViewById(android.R.id.content), home, this::header,
                    () -> steady.moved(SystemClock.uptimeMillis()));
            ((BrowseScreen) screen).show(view, Shown.of(view, home.answer, home.network()));
        } else {
            if (fresh("playing", R.layout.playing, R.string.playing_title)) {
                screen = new PlayingScreen(findViewById(android.R.id.content), home);
                ((PlayingScreen) screen).visible(true);
            }
            ((PlayingScreen) screen).show(view, Shown.of(view, home.answer, home.network()));
        }
    }

    private void start() {
        if (fresh("starting", R.layout.start, R.string.app_name)) screen = new StartScreen(this, home, secret());
        ((StartScreen) screen).show();
    }

    void options(PairingFile.Pairing pairing) {
        String ends = DateTimeFormatter.ofLocalizedDate(FormatStyle.LONG).format(
                Instant.ofEpochSecond(Math.min(pairing.expiresAtUnixSeconds(), 253_402_300_799L)).atZone(ZoneId.systemDefault()));
        if (!fresh("options", R.layout.message, R.string.options_title)) return;
        screen = new MessageScreen(findViewById(android.R.id.content), R.string.options_title,
                getString(R.string.options_text, pairing.origin(), ends))
                .primary(R.string.back_to_player, home::back)
                .other(R.string.pair_again, () -> home.go(Home.Page.PAIR))
                .other(R.string.remove, () -> home.go(Home.Page.REMOVE))
                .other(R.string.about_title, () -> home.go(Home.Page.ABOUT));
    }

    /** Null if this very message is shown already. */
    MessageScreen message(String name, int title, int text) {
        if (!fresh(name + text, R.layout.message, title)) return null;
        var next = new MessageScreen(findViewById(android.R.id.content), title, getText(text));
        screen = next;
        return next;
    }

    private boolean fresh(String name, int layout, int title) {
        if (name.equals(shown)) return false;
        if (screen instanceof PlayingScreen playing) playing.visible(false);
        if (screen instanceof StartScreen starting) starting.leave();
        shown = name;
        place(layout);
        this.<ViewGroup>findViewById(android.R.id.content).getChildAt(0).setAccessibilityPaneTitle(getString(title));
        return true;
    }
}
