package app.cassist.android;

import android.Manifest;
import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.ClipboardManager;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.provider.Settings;
import android.text.Editable;
import android.text.SpannableString;
import android.text.Spanned;
import android.text.TextWatcher;
import android.text.style.ImageSpan;
import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.EditText;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import java.util.ArrayList;
import java.util.List;
import java.util.Objects;

/** The pages from the search to the pairing. {@link Start} says which one, and what is true; nothing is decided here. */
final class StartScreen {
    private final Activity activity;
    private final Home home;
    private final Start start;
    private final boolean secret;
    private final ScrollView form;
    private final ViewGroup content;
    private Start.Page shown;
    private List<Object> rows;
    private Sheet sheet;
    private Object sheetFor;
    private View tapped;
    /** Only while the page to scan is seen. */
    private Eye eye;
    private String seen;
    /** The filled button is the one that helps now. */
    private boolean scanFirst;
    /** The way for whoever has not opened Cassist's web page yet is open. */
    private boolean helped;

    StartScreen(Activity activity, Home home, boolean secret) {
        this.activity = activity;
        this.home = home;
        this.secret = secret;
        start = home.start();
        form = activity.findViewById(R.id.form);
        content = activity.findViewById(R.id.content);
        activity.findViewById(R.id.back).setOnClickListener(v -> home.back());
    }

    /** The window is going, or another screen comes. */
    void leave() {
        rest();
        if (sheet != null) sheet.close();
        sheet = null;
    }

    /** The camera must not run when nobody looks. */
    void rest() {
        if (eye != null) eye.close();
        eye = null;
    }

    void show() {
        if (shown != start.page()) open();
        switch (start.page()) {
            case SEARCH -> search();
            case STEPS -> steps();
            case ADDRESS -> error(start.problem() == Start.Problem.ADDRESS ? R.string.address_wrong : 0, R.id.address);
            case PASTE -> error(start.problem() == Start.Problem.CODE ? R.string.paste_wrong : 0, R.id.code);
            case CONFIRM -> confirm();
            case SCAN -> scan();
            case NEW -> { }
        }
        sheet();
    }

    private void open() {
        rest();
        seen = null;
        shown = start.page();
        rows = null;
        scanFirst = true;
        content.removeAllViews();
        LayoutInflater.from(activity).inflate(switch (shown) {
            case SEARCH -> R.layout.start_search;
            case STEPS -> R.layout.start_steps;
            case SCAN -> R.layout.start_scan;
            case ADDRESS -> R.layout.start_address;
            case PASTE -> R.layout.start_paste;
            case CONFIRM -> R.layout.start_confirm;
            case NEW -> R.layout.start_new;
        }, content, true);
        form.scrollTo(0, 0);
        activity.findViewById(R.id.back).setVisibility(home.canGoBack() ? View.VISIBLE : View.GONE);
        String title = switch (shown) {
            case SEARCH -> activity.getString(R.string.app_name);
            case SCAN -> activity.getString(R.string.start_scan);
            case STEPS -> activity.getString(R.string.steps_title, start.chosen() == null ? activity.getString(R.string.app_name) : start.chosen().name());
            case ADDRESS -> activity.getString(R.string.address_title);
            case PASTE -> activity.getString(R.string.paste_title);
            case CONFIRM -> activity.getString(R.string.confirm_title);
            case NEW -> activity.getString(R.string.new_title);
        };
        activity.<TextView>findViewById(R.id.title).setText(title);
        form.setAccessibilityPaneTitle(title);
        click(R.id.fresh, () -> start.open(Start.Page.NEW));
        click(R.id.paste, () -> start.open(Start.Page.PASTE));
        click(R.id.why, () -> start.why(true));
        click(R.id.steps_help, () -> { helped = !helped; help(); });
        click(R.id.scan, () -> start.open(Start.Page.SCAN));
        if (activity.findViewById(R.id.scan) != null) {
            visible(R.id.scan, Eye.there(activity));
            icon(R.id.scan, R.drawable.ic_scan);
        }
        switch (shown) {
            case SEARCH -> {
                if (big()) activity.<TextView>findViewById(R.id.brand).setCompoundDrawables(null, null, null, null);
                // A phone held sideways needs its height for the buttons.
                if (activity.getResources().getConfiguration().screenHeightDp < 480) visible(R.id.brand, false);
                icon(R.id.type, R.drawable.ic_edit);
                click(R.id.type, () -> start.open(Start.Page.ADDRESS));
                click(R.id.again, start::lookAgain);
                click(R.id.wifi, this::wifi);
                click(R.id.none_fresh, () -> start.open(Start.Page.NEW));
            }
            case NEW -> {
                click(R.id.about, () -> home.go(Home.Page.ABOUT));
                click(R.id.scan_theirs, () -> start.open(Start.Page.SCAN));
                visible(R.id.scan_theirs, Eye.there(activity));
                icon(R.id.scan_theirs, R.drawable.ic_scan);
            }
            case ADDRESS -> {
                Texts.show(activity.findViewById(R.id.address_label), words(R.string.address_label));
                field(R.id.address, () -> start.typed(text(R.id.address)));
            }
            case PASTE -> {
                field(R.id.code, () -> start.code(text(R.id.code)));
                click(R.id.from_clipboard, this::paste);
            }
            case CONFIRM -> {
                activity.<TextView>findViewById(R.id.offer_name).setText(start.name());
                address(activity.findViewById(R.id.offer_number), start.read().origin);
                activity.<EditText>findViewById(R.id.own_name).setText(home.phone);
                watch(R.id.own_name, () -> home.phone = text(R.id.own_name));
                click(R.id.submit, start::confirm);
                click(R.id.cancel, home::back);
            }
            case STEPS -> { helped = start.chosen() != null && !claimed(); help(); } // An address of one's own is no danger.
            case SCAN -> { }
        }
    }

    private void scan() {
        var camera = start.camera();
        boolean allowed = activity.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED;
        if (allowed && (camera == Start.Camera.ASK || camera == Start.Camera.REFUSED)) { start.camera(Start.Camera.ALLOWED); return; }
        boolean refused = camera == Start.Camera.REFUSED, stands = refused || camera == Start.Camera.BROKEN;
        visible(R.id.scan_works, !stands);
        visible(R.id.scan_refused, stands);
        if (stands) {
            rest();
            activity.<ImageView>findViewById(R.id.scan_sign).setImageResource(refused ? R.drawable.ic_lock : R.drawable.ic_info);
            activity.<TextView>findViewById(R.id.scan_refused_title).setText(refused ? R.string.scan_refused : R.string.scan_broken);
            activity.<TextView>findViewById(R.id.scan_refused_text).setText(refused ? R.string.scan_refused_text : R.string.scan_broken_text);
            activity.<Button>findViewById(R.id.scan_again).setText(refused ? R.string.scan_settings : R.string.try_again);
            click(R.id.scan_again, refused ? this::permissions : () -> start.camera(Start.Camera.ALLOWED));
            return;
        }
        activity.<TextView>findViewById(R.id.scan_hint).setText(start.problem() == Start.Problem.CODE ? R.string.scan_wrong : R.string.scan_hint);
        // Dark, and not empty, as long as there is nothing to see.
        activity.findViewById(R.id.camera).setVisibility(camera == Start.Camera.ALLOWED ? View.VISIBLE : View.INVISIBLE);
        if (camera == Start.Camera.ASK) {
            start.camera(Start.Camera.ASKED);
            activity.requestPermissions(new String[]{Manifest.permission.CAMERA}, 1);
        } else if (camera == Start.Camera.ALLOWED && eye == null) {
            eye = new Eye(activity.findViewById(R.id.camera), this::read, () -> start.camera(Start.Camera.BROKEN));
            eye.open();
        }
    }

    /** A code that lies there is seen again and again. */
    private void read(String text) {
        if (text.equals(seen)) return;
        seen = text;
        start.code(text);
    }

    private void permissions() {
        activity.startActivity(new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", activity.getPackageName(), null)));
    }

    private void click(int id, Runnable action) {
        View view = activity.findViewById(id);
        if (view != null) view.setOnClickListener(v -> { tapped = v; action.run(); });
    }

    private String text(int field) { return activity.<EditText>findViewById(field).getText().toString(); }

    private void watch(int field, Runnable changed) {
        activity.<EditText>findViewById(field).addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) { }
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) { }
            @Override public void afterTextChanged(Editable text) { changed.run(); }
        });
    }

    private void field(int id, Runnable submit) {
        var button = activity.findViewById(R.id.submit);
        Runnable filled = () -> button.setEnabled(!text(id).isBlank());
        filled.run();
        watch(id, filled);
        click(R.id.submit, submit);
        activity.<EditText>findViewById(id).setOnEditorActionListener((v, action, event) -> { if (button.isEnabled()) submit.run(); return true; });
    }

    /** Only after a tap, so that Android's own note about the clipboard surprises nobody. */
    private void paste() {
        var clip = activity.getSystemService(ClipboardManager.class).getPrimaryClip();
        if (clip != null && clip.getItemCount() > 0) activity.<EditText>findViewById(R.id.code).setText(clip.getItemAt(0).coerceToText(activity));
    }

    private void wifi() {
        try { activity.startActivity(new Intent(Settings.ACTION_WIFI_SETTINGS)); }
        catch (ActivityNotFoundException none) { activity.startActivity(new Intent(Settings.ACTION_SETTINGS)); }
    }

    /** An icon in the line of the words, so that both stand in the middle together. */
    private void icon(int id, int drawable) {
        Button button = activity.findViewById(id);
        var image = Objects.requireNonNull(activity.getDrawable(drawable)).mutate();
        int size = (int) (button.getTextSize() * 1.3f);
        image.setBounds(0, 0, size, size);
        image.setTint(button.getCurrentTextColor());
        var words = new SpannableString("\u2060  " + button.getText());
        words.setSpan(new ImageSpan(image, ImageSpan.ALIGN_CENTER), 0, 1, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        button.setContentDescription(button.getText());
        button.setText(words);
    }

    private boolean big() { return activity.getResources().getConfiguration().fontScale > 1.5f; }
    private void visible(int id, boolean now) { activity.findViewById(id).setVisibility(now ? View.VISIBLE : View.GONE); }

    private void search() {
        var nearby = start.nearby();
        var state = nearby.state();
        visible(R.id.no_wifi, state == Nearby.State.NO_NETWORK);
        visible(R.id.none, state == Nearby.State.NONE);
        visible(R.id.fresh, state != Nearby.State.NONE); // Then it stands in the box above.
        boolean first = state != Nearby.State.NO_NETWORK;
        if (first != scanFirst) {
            scanFirst = first;
            Button scan = activity.findViewById(R.id.scan);
            scan.setBackgroundResource(first ? R.drawable.pill_primary : R.drawable.pill_outline);
            scan.setTextColor(activity.getColorStateList(first ? R.color.pill_text : R.color.ink));
            scan.setText(R.string.start_scan);
            icon(R.id.scan, R.drawable.ic_scan);
        }
        visible(R.id.looking, state == Nearby.State.LOOKING);
        TextView title = activity.findViewById(R.id.near_title);
        boolean titled = state == Nearby.State.LOOKING || state == Nearby.State.FOUND;
        visible(R.id.near_title, titled);
        int words = state == Nearby.State.FOUND ? R.string.start_found : R.string.start_near;
        if (titled && !activity.getString(words).contentEquals(title.getText())) title.setText(words);
        var next = new ArrayList<Object>();
        for (var offer : nearby.offers()) next.add(List.of(offer.id(), offer.name(), nearby.nameTwice(offer)));
        if (next.equals(rows)) return; // Nothing moves under a finger without a reason.
        rows = next;
        ViewGroup list = activity.findViewById(R.id.offers);
        list.removeAllViews();
        for (var offer : nearby.offers()) {
            LinearLayout row = (LinearLayout) LayoutInflater.from(activity).inflate(R.layout.start_offer, list, false);
            row.<TextView>findViewById(R.id.offer_name).setText(offer.name());
            row.findViewById(R.id.offer_own).setVisibility(nearby.own(offer.id()) ? View.VISIBLE : View.GONE);
            row.findViewById(R.id.offer_twice).setVisibility(nearby.nameTwice(offer) ? View.VISIBLE : View.GONE);
            var pair = row.<Button>findViewById(R.id.offer_pair);
            pair.setContentDescription(activity.getString(R.string.start_choose_named, offer.name()));
            pair.setOnClickListener(v -> start.choose(offer.id()));
            if (big()) { // The button below the words, over the whole width.
                row.setOrientation(LinearLayout.VERTICAL);
                full(row.findViewById(R.id.offer_words), 0);
                full(pair, (int) (10 * activity.getResources().getDisplayMetrics().density));
            }
            list.addView(row);
        }
    }

    private static void full(View view, int top) {
        var place = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        place.topMargin = top;
        view.setLayoutParams(place);
    }

    /** The address of the chosen one is only what somebody in the network said. */
    private boolean claimed() { return start.chosen().id() != null && !start.nearby().own(start.chosen().id()); }

    /** It is no link, and nobody can turn it into one. */
    private static void address(TextView view, LocalOrigin origin) { Texts.show(view, origin.uri().toString()); }

    /** Whoever has the page open already reads no warning that is not for him. The address is never seen without it. */
    private void help() {
        visible(R.id.steps_way, helped);
        condition();
        Button button = activity.findViewById(R.id.steps_help);
        button.setStateDescription(activity.getString(helped ? R.string.opened : R.string.closed));
        var arrow = Objects.requireNonNull(activity.getDrawable(helped ? R.drawable.ic_opened : R.drawable.ic_open)).mutate();
        arrow.setTint(button.getCurrentTextColor());
        button.setCompoundDrawablesRelativeWithIntrinsicBounds(null, null, arrow, null);
    }

    /** For everybody: also who opens the page as always can be warned, and would hand the session to a false Cassist. */
    private void condition() {
        boolean seen = helped && start.chosen() != null && start.chosen().origin() != null && !claimed();
        activity.<TextView>findViewById(R.id.steps_if).setText(seen ? R.string.browser_if : R.string.browser_if_new);
    }

    private void steps() {
        var chosen = start.chosen();
        if (chosen == null) return;
        boolean known = chosen.origin() != null;
        visible(R.id.steps_known, known);
        condition();
        visible(R.id.steps_checking, !known && chosen.answer() == null);
        visible(R.id.steps_silent, !known && chosen.answer() != null);
        if (known) {
            address(activity.findViewById(R.id.page_address), chosen.origin());
            // Anybody at home can announce an address, also one that leads to a false page.
            visible(R.id.steps_announced, claimed());
            activity.<TextView>findViewById(R.id.steps_says).setText(claimed() ? R.string.steps_says : R.string.steps_says_known);
        }
        if (!known && chosen.answer() != null) {
            TextView words = activity.findViewById(R.id.steps_silent_text);
            int text = chosen.answer() == Knock.Answer.NOWHERE ? R.string.steps_nowhere : R.string.steps_silent;
            if (!activity.getString(text).contentEquals(words.getText())) words.setText(text);
            click(R.id.steps_again, start::askAgain);
            click(R.id.steps_type, () -> start.open(Start.Page.ADDRESS));
        }
    }

    private void error(int text, int field) {
        TextView view = activity.findViewById(R.id.field_error);
        view.setVisibility(text == 0 ? View.GONE : View.VISIBLE);
        Texts.show(view, text == 0 ? "" : activity.getString(text)); // The same words after another try are spoken again.
        if (text != 0) activity.findViewById(field).requestFocus();
    }

    private void confirm() {
        boolean busy = home.pairing();
        activity.findViewById(R.id.submit).setEnabled(!busy);
        activity.findViewById(R.id.own_name).setEnabled(!busy);
        visible(R.id.progress, busy);
    }

    // What rises from below

    private void sheet() {
        Object wanted = start.why() ? "why" : start.problem() == Start.Problem.ANOTHER ? start.read() : !home.pairing() && home.problem != null
                && home.problem != PairingFlow.Outcome.CANCELLED ? home.problem : null;
        if (Objects.equals(wanted, sheetFor)) return;
        if (sheet != null) sheet.close();
        sheet = null;
        sheetFor = wanted;
        if (wanted == null) return;
        sheet = start.why() ? why() : wanted instanceof PairingCode ? another() : problem(home.problem);
        sheet.show(secret);
    }

    private CharSequence words(int id, Object... values) { return values.length == 0 ? activity.getText(id) : activity.getString(id, values); }

    private Sheet why() {
        var chosen = start.chosen();
        return new Sheet(activity, tapped, words(R.string.browser_title), chosen == null || chosen.origin() == null || claimed() ? words(R.string.browser_text_new)
                : words(R.string.browser_text, chosen.origin().uri()), () -> start.why(false)).out(words(R.string.close));
    }

    private Sheet another() {
        var chosen = start.chosen();
        String host = start.read().origin.uri().toString();
        String its = start.name().equals(start.read().origin.host()) ? host : activity.getString(R.string.another_named, start.name(), host);
        return new Sheet(activity, tapped, words(R.string.another_title), words(R.string.another_text, chosen.name(), its, start.name()), start::understood)
                .primary(words(Eye.there(activity) ? R.string.another_scan : R.string.another_code), () -> {
                    start.understood();
                    if (Eye.there(activity)) start.open(Start.Page.SCAN);
                })
                .other(words(R.string.another_pair, start.name()), start::takeAnother).out(words(R.string.cancel));
    }

    private Sheet problem(PairingFlow.Outcome outcome) {
        var code = start.read();
        String name = code == null ? "" : start.name(), host = code == null ? "" : code.origin.host();
        return switch (outcome) {
            case CODE_REFUSED, SENT_BEFORE -> sheet(R.string.refused_title, words(R.string.refused_text)).out(words(R.string.close));
            case CANNOT_REACH, NO_LOCAL_NETWORK -> new Sheet(activity, tapped, words(R.string.unreached_title, name), words(R.string.unreached_text, host, activity.getString(R.string.address_guide)), home::understood)
                    .primary(words(R.string.try_again), start::confirm).other(words(R.string.start_wifi_settings), this::wifi).out(words(R.string.cancel));
            case NOT_CONFIRMED -> sheet(R.string.not_confirmed_title, start.codeAddress() == null ? words(R.string.unproven_text_name) : words(R.string.unproven_text, start.codeAddress())).primary(words(R.string.try_again), start::confirm).out(words(R.string.cancel));
            case UPDATE_NEEDED -> sheet(R.string.old_title, words(R.string.old_text)).primary(words(R.string.try_again), start::confirm).out(words(R.string.cancel));
            case OTHER_PLAYER -> sheet(R.string.other_title, words(R.string.other_text)).out(words(R.string.close));
            case NOT_SAVED -> sheet(R.string.unsaved_title, words(R.string.unsaved_text)).primary(words(R.string.try_again), start::confirm).out(words(R.string.cancel));
            case STORE_UNAVAILABLE -> sheet(R.string.store_title, words(R.string.store_text)).primary(words(R.string.try_again), start::confirm).out(words(R.string.cancel));
            case UNREADABLE -> sheet(R.string.unreadable_title, words(R.string.unreadable_text)).out(words(R.string.close));
            case PAIRED, PAIRED_AGAIN, CANCELLED, UNCERTAIN -> throw new IllegalArgumentException("Not a sheet");
        };
    }

    private Sheet sheet(int title, CharSequence text) { return new Sheet(activity, tapped, words(title), text, home::understood); }
}
