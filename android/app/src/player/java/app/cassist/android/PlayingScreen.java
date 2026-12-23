package app.cassist.android;

import android.content.res.ColorStateList;
import android.os.SystemClock;
import android.view.View;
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
    private boolean visible;
    /** The track that the user is moving in, or 0. */
    private long movingIn;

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
            if (model.snapshot() == null) return;
            boolean playing = model.snapshot().state() == Player.State.PLAYING;
            home.command(Player.Command.of(playing ? Player.Kind.PAUSE : Player.Kind.RESUME));
        });
        previous.setOnClickListener(v -> home.command(Player.Command.of(Player.Kind.PREVIOUS)));
        next.setOnClickListener(v -> home.command(Player.Command.of(Player.Kind.NEXT)));
        stop.setOnClickListener(v -> home.command(Player.Command.of(Player.Kind.STOP)));
        // Said when somebody asks. Setting it on the view would make TalkBack speak every second.
        seek.setAccessibilityDelegate(new View.AccessibilityDelegate() {
            @Override public void onInitializeAccessibilityNodeInfo(View host, AccessibilityNodeInfo info) {
                super.onInitializeAccessibilityNodeInfo(host, info);
                info.setStateDescription(times.getText());
            }
        });
        seek.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            private boolean touching;
            @Override public void onStartTrackingTouch(SeekBar bar) {
                touching = true;
                root.removeCallbacks(settled);
                begin();
            }
            @Override public void onProgressChanged(SeekBar bar, int value, boolean fromUser) {
                if (!fromUser) return;
                begin();
                showTimes(value);
                if (touching) return;
                root.removeCallbacks(settled);
                root.postDelayed(settled, SETTLE_MS);
            }
            @Override public void onStopTrackingTouch(SeekBar bar) {
                touching = false;
                sendSeek();
            }
        });
    }

    void show(PlayerView latest, CommandResult result) {
        model = latest;
        var snapshot = latest.snapshot();
        var song = snapshot == null ? null : snapshot.track();
        // The track changed under the user's finger: that position means nothing now.
        if (movingIn != 0 && (song == null || song.instance() != movingIn || !canCommand())) cancelSeek();
        notice(snapshot);
        text(track, song == null ? null : song.title());
        var place = snapshot == null ? null : snapshot.queue();
        shown(root.findViewById(R.id.track_label), song != null && latest.stale());
        text(queue, place == null ? null : root.getContext().getString(
                place.truncated() ? R.string.queue_place_cut : R.string.queue_place, place.position(), place.length()));
        boolean active = song != null && snapshot.state() != Player.State.FAILED;
        text(state, !active ? null : root.getContext().getString(latest.stale() ? R.string.state_last_known
                : snapshot.state() == Player.State.PLAYING ? R.string.state_playing : R.string.state_paused));
        boolean seekable = active && song.durationMs() != null && song.durationMs() > 0;
        shown(times, active);
        shown(seek, seekable);
        if (seekable) seek.setMax(song.durationMs().intValue());

        boolean control = snapshot != null && !latest.viewOnly();
        boolean playing = active && snapshot.state() == Player.State.PLAYING;
        toggle.setText(playing ? R.string.pause : R.string.play);
        toggle.setCompoundDrawablesRelativeWithIntrinsicBounds(0, playing ? R.drawable.ic_pause : R.drawable.ic_play, 0, 0);
        shown(root.findViewById(R.id.transport), control && active);
        for (var button : new Button[]{toggle, previous, next}) enabled(button, canCommand());
        shown(stop, control && song != null);
        enabled(stop, latest.stopAllowed());
        seek.setEnabled(control && canCommand());

        int said = result == null ? 0 : Texts.command(result);
        text(answer, said == 0 || model.unconfirmed() ? null : root.getContext().getString(said));
        shown(browse, snapshot != null && !latest.stale());
        shown(reconnect, latest.access() == PlayerView.Access.WAITING);

        var gone = snapshot == null ? null : snapshot.skipped();
        text(skipped, gone == null ? null : root.getResources().getQuantityString(
                R.plurals.skipped, gone.count(), gone.count(), gone.lastTitle()));
        position();
        schedule();
    }

    /** The position moves only while somebody can see it. */
    void visible(boolean now) {
        visible = now;
        if (!now) cancelSeek();
        if (model == null) return;
        position();
        schedule();
    }

    private void notice(Player.Snapshot snapshot) {
        int title = 0, body = 0;
        if (snapshot == null) { title = R.string.checking_title; body = R.string.checking_text; }
        else if (model.stale()) { title = R.string.waiting_title; body = R.string.waiting_text; }
        else if (model.unconfirmed()) { title = R.string.unconfirmed_title; body = R.string.unconfirmed_text; }
        else if (snapshot.state() == Player.State.FAILED) { title = R.string.failed_title; body = Texts.failure(snapshot.error()); }
        else if (snapshot.state() == Player.State.STOPPED) { title = R.string.nothing_title; body = R.string.nothing_text; }
        else if (model.viewOnly()) { title = R.string.view_only_title; body = R.string.view_only_text; }
        shown(root.findViewById(R.id.notice), title != 0);
        boolean problem = snapshot != null && (model.stale() || model.unconfirmed() || snapshot.state() == Player.State.FAILED);
        int color = root.getContext().getColor(problem ? R.color.warning : R.color.accent);
        noticeTitle.setTextColor(color);
        noticeTitle.setCompoundDrawablesRelativeWithIntrinsicBounds(problem ? R.drawable.ic_warning : R.drawable.ic_info, 0, 0, 0);
        noticeTitle.setCompoundDrawableTintList(ColorStateList.valueOf(color));
        root.findViewById(R.id.notice).setBackgroundResource(problem ? R.drawable.notice_problem : R.drawable.notice);
        root.<TextView>findViewById(R.id.reach).setText(snapshot != null && model.stale() ? R.string.offline : R.string.local_only);
        // The most useful next step is the filled button.
        boolean choose = snapshot != null && (snapshot.state() == Player.State.STOPPED || snapshot.state() == Player.State.FAILED);
        browse.setBackgroundResource(choose ? R.drawable.button_primary : R.drawable.button_row);
        browse.setTextColor(root.getContext().getColor(choose ? R.color.on_primary : R.color.ink));
        text(noticeTitle, title == 0 ? null : root.getContext().getString(title));
        text(noticeText, body == 0 ? null : root.getContext().getString(body));
    }

    private boolean canCommand() { return model.commandsAllowed() && !model.commandRunning(); }

    private void begin() {
        var snapshot = model.snapshot();
        if (movingIn == 0 && snapshot != null && snapshot.track() != null) movingIn = snapshot.track().instance();
    }

    private void sendSeek() {
        root.removeCallbacks(settled);
        long instance = movingIn;
        movingIn = 0;
        if (instance != 0 && canCommand()) home.command(Player.Command.seek(seek.getProgress(), instance));
        position();
    }

    private void cancelSeek() {
        root.removeCallbacks(settled);
        movingIn = 0;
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
        if (movingIn != 0 || snapshot == null || snapshot.track() == null) return;
        // Without a connection the estimate would run on without any evidence.
        long at = !model.stale() ? PlayerPosition.estimate(snapshot, SystemClock.elapsedRealtimeNanos()) : snapshot.track().positionMs();
        seek.setProgress((int) at);
        showTimes(at);
    }

    private void showTimes(long at) {
        var song = model.snapshot() == null ? null : model.snapshot().track();
        if (song == null) return;
        String length = song.durationMs() == null
                ? root.getContext().getString(R.string.position_unknown_length) : time(song.durationMs());
        text(times, root.getContext().getString(R.string.position_spoken, time(at), length));
    }

    static String time(long ms) {
        long seconds = ms / 1000, minutes = seconds / 60;
        return minutes < 60 ? String.format(Locale.ROOT, "%d:%02d", minutes, seconds % 60)
                : String.format(Locale.ROOT, "%d:%02d:%02d", minutes / 60, minutes % 60, seconds % 60);
    }

    private static void text(TextView view, String value) {
        // Setting the same text again would make TalkBack read it again.
        if (value != null && !value.contentEquals(view.getText())) view.setText(value);
        shown(view, value != null);
    }

    private static void shown(View view, boolean now) { view.setVisibility(now ? View.VISIBLE : View.GONE); }

    private static void enabled(View view, boolean now) {
        view.setEnabled(now);
        view.setAlpha(now ? 1f : 0.55f);
    }
}
