package app.cassist.android;

import android.annotation.SuppressLint;
import android.content.res.ColorStateList;
import android.os.SystemClock;
import android.view.MotionEvent;
import android.view.View;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.widget.Button;
import android.widget.SeekBar;
import android.widget.TextView;
import java.util.Locale;

/** Shows one state of the player and reports what the user wants. It decides nothing itself. */
final class PlayingScreen {
    private static final int TICK_MS = 1000;
    /** TalkBack and a keyboard move in steps and never say when they are done. */
    private static final int SETTLE_MS = 700;

    private final View root;
    private final Home home;
    private final TextView noticeTitle, noticeText, track, queue, state, times, skipped, answer;
    private final SeekBar seek;
    private final Button toggle, previous, next, stop, browse, reconnect;
    private final Runnable tick = this::tick, settled = this::sendSeek;
    private PlayerView model;
    private Shown now;
    private boolean visible;
    private final SeekMove move = new SeekMove();
    /** The last position that was shown with a connection, and its track. */
    private long last, lastOf;

    @SuppressLint("ClickableViewAccessibility") // Touches only pass through, or are ignored.
    PlayingScreen(View root, Home home) {
        this.root = root;
        this.home = home;
        noticeTitle = root.findViewById(R.id.notice_title);
        noticeText = root.findViewById(R.id.notice_text);
        track = root.findViewById(R.id.track);
        queue = root.findViewById(R.id.queue);
        state = root.findViewById(R.id.state);
        times = root.findViewById(R.id.times);
        skipped = root.findViewById(R.id.skipped);
        seek = root.findViewById(R.id.seek);
        toggle = root.findViewById(R.id.toggle);
        previous = root.findViewById(R.id.previous);
        next = root.findViewById(R.id.next);
        stop = root.findViewById(R.id.stop);
        answer = root.findViewById(R.id.answer);
        browse = root.findViewById(R.id.browse);
        reconnect = root.findViewById(R.id.reconnect);
        browse.setOnClickListener(v -> home.go(Home.Page.BROWSE));
        reconnect.setOnClickListener(v -> home.retry());
        root.findViewById(R.id.options).setOnClickListener(v -> home.go(Home.Page.OPTIONS));
        toggle.setOnClickListener(v -> {
            boolean playing = model.snapshot() != null && model.snapshot().state() == Player.State.PLAYING;
            tap(now.transport(), playing ? Player.Kind.PAUSE : Player.Kind.RESUME);
        });
        previous.setOnClickListener(v -> tap(now.transport(), Player.Kind.PREVIOUS));
        next.setOnClickListener(v -> tap(now.transport(), Player.Kind.NEXT));
        stop.setOnClickListener(v -> tap(now.stop(), Player.Kind.STOP));
        // Said when somebody asks. Setting it on the view would make TalkBack speak every second.
        seek.setAccessibilityDelegate(new View.AccessibilityDelegate() {
            @Override public void onInitializeAccessibilityNodeInfo(View host, AccessibilityNodeInfo info) {
                super.onInitializeAccessibilityNodeInfo(host, info);
                info.setStateDescription(times.getText());
            }
        });
        seek.setOnTouchListener((bar, event) -> {
            if (move.ignores(event.getActionMasked() == MotionEvent.ACTION_DOWN, seekable())) return true;
            if (event.getActionMasked() == MotionEvent.ACTION_CANCEL) move.drop();
            return false;
        });
        seek.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override public void onStartTrackingTouch(SeekBar bar) {
                root.removeCallbacks(settled);
                move.touch(bar.getProgress(), seekable());
            }
            @Override public void onProgressChanged(SeekBar bar, int value, boolean fromUser) {
                if (!fromUser) return;
                if (!move.moved(value, seekable())) {
                    if (!move.touching()) position();
                    return;
                }
                showTimes(value);
                if (move.touching()) return;
                root.removeCallbacks(settled);
                root.postDelayed(settled, SETTLE_MS);
            }
            @Override public void onStopTrackingTouch(SeekBar bar) { sendSeek(); }
        });
    }

    void show(PlayerView latest, Shown shown) {
        model = latest;
        now = shown;
        if (move.latest(seekable())) letGo();
        if (move.shown(-1) < 0) root.removeCallbacks(settled);
        var snapshot = latest.snapshot();
        var song = snapshot == null ? null : snapshot.track();
        notice();
        // A shorter title leaves the space of a longer one, so that the buttons below never move up under a finger.
        for (var view : new TextView[]{track, queue}) view.setMinHeight(song == null ? 0 : Math.max(view.getMinHeight(), view.getHeight()));
        text(track, song == null ? null : song.title());
        var place = snapshot == null ? null : snapshot.queue();
        shown(root.findViewById(R.id.track_label), song != null && latest.stale());
        text(queue, place == null ? null : root.getContext().getString(
                place.truncated() ? R.string.queue_place_cut : R.string.queue_place, place.position(), place.length()));
        boolean active = song != null && snapshot.state() != Player.State.FAILED;
        text(state, !active ? null : root.getContext().getString(snapshot.state() == Player.State.PLAYING
                ? latest.stale() ? R.string.state_last_playing : R.string.state_playing
                : latest.stale() ? R.string.state_last_paused : R.string.state_paused));
        var bar = Shown.bar(snapshot);
        shown(times, active);
        seek.setVisibility(bar == Shown.Bar.THERE ? View.VISIBLE : bar == Shown.Bar.WAITING ? View.INVISIBLE : View.GONE);
        if (bar == Shown.Bar.THERE) {
            int length = song.durationMs().intValue();
            seek.setMax(length);
            // setMax() makes the step of a key longer for a long track, and never shorter again.
            seek.setKeyProgressIncrement(Math.max(1, Math.min(10_000, length / 20)));
        }

        boolean playing = active && snapshot.state() == Player.State.PLAYING;
        toggle.setText(playing ? R.string.pause : R.string.play);
        // The colour comes from the text each time: the style does not reach an icon that is changed later.
        var icon = root.getContext().getDrawable(playing ? R.drawable.ic_pause : R.drawable.ic_play).mutate();
        icon.setTint(toggle.getCurrentTextColor());
        toggle.setCompoundDrawablesRelativeWithIntrinsicBounds(null, icon, null, null);
        toggle.setCompoundDrawableTintList(ColorStateList.valueOf(toggle.getCurrentTextColor()));
        shown(root.findViewById(R.id.transport), now.transport() != Shown.Press.HIDDEN);
        for (var button : new Button[]{toggle, previous, next}) press(button, now.transport());
        press(stop, now.stop());
        seek.setEnabled(now.transport() == Shown.Press.READY || now.transport() == Shown.Press.BUSY);

        text(answer, now.answer() == 0 ? null : root.getContext().getString(now.answer()));
        shown(browse, now.choose());
        browse.setText(latest.viewOnly() ? R.string.browse_look : R.string.browse_open);
        shown(reconnect, now.reconnect());

        var gone = snapshot == null ? null : snapshot.skipped();
        text(skipped, gone == null ? null : root.getResources().getQuantityString(
                R.plurals.skipped, gone.count(), gone.count(), gone.lastTitle()));
        position();
        schedule();
    }

    /** The position moves only while somebody can see it. */
    void visible(boolean seen) {
        visible = seen;
        if (!seen && model != null && move.latest(0)) letGo();
        if (!seen) root.removeCallbacks(settled);
        if (model == null) return;
        position();
        schedule();
    }

    private void notice() {
        shown(root.findViewById(R.id.notice), now.title() != 0);
        int color = root.getContext().getColor(now.problem() ? R.color.warning : R.color.accent);
        noticeTitle.setTextColor(color);
        noticeTitle.setCompoundDrawablesRelativeWithIntrinsicBounds(now.problem() ? R.drawable.ic_warning : R.drawable.ic_info, 0, 0, 0);
        noticeTitle.setCompoundDrawableTintList(ColorStateList.valueOf(color));
        root.findViewById(R.id.notice).setBackgroundResource(now.problem() ? R.drawable.notice_problem : R.drawable.notice);
        root.<TextView>findViewById(R.id.reach).setText(now.offline() ? R.string.offline : R.string.local_only);
        // The most useful next step is the filled button.
        browse.setBackgroundResource(now.chooseFirst() ? R.drawable.button_primary : R.drawable.button_row);
        browse.setTextColor(root.getContext().getColor(now.chooseFirst() ? R.color.on_primary : R.color.ink));
        text(noticeTitle, now.title() == 0 ? null : root.getContext().getString(now.title()));
        text(noticeText, now.text() == 0 ? null : root.getContext().getString(now.text()));
    }

    /** The track in which a seek may be sent now, or 0. */
    private long seekable() { return now.transport() == Shown.Press.READY ? model.snapshot().track().instance() : 0; }

    private void sendSeek() {
        root.removeCallbacks(settled);
        var command = move.end();
        if (command != null && command.trackInstance() == seekable()) home.command(command);
        position();
    }

    /** The bar must forget the finger, or it would go on with it in the next track. */
    private void letGo() {
        long time = SystemClock.uptimeMillis();
        var cancel = MotionEvent.obtain(time, time, MotionEvent.ACTION_CANCEL, 0, 0, 0);
        seek.onTouchEvent(cancel);
        cancel.recycle();
    }

    private void tick() {
        position();
        schedule();
    }

    private void schedule() {
        root.removeCallbacks(tick);
        if (visible && !model.stale() && model.snapshot() != null && model.snapshot().state() == Player.State.PLAYING)
            root.postDelayed(tick, TICK_MS);
    }

    private void position() {
        var snapshot = model.snapshot();
        if (snapshot == null || snapshot.track() == null) return;
        // Without a connection the estimate would run on without any evidence, so the last one stays.
        if (!model.stale()) {
            last = PlayerPosition.estimate(snapshot, SystemClock.elapsedRealtimeNanos());
            lastOf = snapshot.track().instance();
        }
        long at = move.shown(lastOf == snapshot.track().instance() ? last : snapshot.track().positionMs());
        seek.setProgress((int) at);
        showTimes(at);
    }

    private void showTimes(long at) {
        var song = model.snapshot() == null ? null : model.snapshot().track();
        if (song == null) return;
        // Only the time without a length: words for it could need a second line, and move the buttons.
        text(times, song.durationMs() == null ? time(at)
                : root.getContext().getString(R.string.position_spoken, time(at), time(song.durationMs())));
    }

    static String time(long ms) {
        long seconds = ms / 1000, minutes = seconds / 60;
        return minutes < 60 ? String.format(Locale.ROOT, "%d:%02d", minutes, seconds % 60)
                : String.format(Locale.ROOT, "%d:%02d:%02d", minutes / 60, minutes % 60, seconds % 60);
    }

    static void text(TextView view, String value) {
        // Setting the same text again would make TalkBack read it again.
        if (value != null && !value.contentEquals(view.getText())) view.setText(value);
        shown(view, value != null);
    }

    static void shown(View view, boolean now) { view.setVisibility(now ? View.VISIBLE : View.GONE); }

    private void tap(Shown.Press press, Player.Kind kind) { if (press == Shown.Press.READY) home.command(Player.Command.of(kind)); }

    private static final View.AccessibilityDelegate DIMMED = new View.AccessibilityDelegate() {
        @Override public void onInitializeAccessibilityNodeInfo(View host, AccessibilityNodeInfo info) {
            super.onInitializeAccessibilityNodeInfo(host, info);
            info.setEnabled(false);
        }
    };

    static void press(View view, Shown.Press press) {
        shown(view, press != Shown.Press.HIDDEN);
        // A disabled view would hand the focus of a keyboard to its neighbour, perhaps Stop.
        // So it only looks and sounds disabled, and tap() ignores it.
        view.setAlpha(press == Shown.Press.READY ? 1f : 0.55f);
        var delegate = press == Shown.Press.READY ? null : DIMMED;
        if (view.getAccessibilityDelegate() == delegate) return;
        view.setAccessibilityDelegate(delegate);
        // Only setEnabled() would tell TalkBack by itself.
        view.sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED);
    }
}
