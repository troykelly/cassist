package app.cassist.android;

import android.view.View;
import android.widget.Button;
import android.widget.SeekBar;
import android.widget.TextView;
import java.util.Locale;

/** Shows one state of the player and reports what the user wants. It decides nothing itself. */
final class PlayingScreen {
    /**
     * What to show. Without a snapshot the player was not heard yet.
     *
     * @param live the snapshot is current, and not the last one before the connection was lost
     * @param unconfirmed the player did not confirm the last action
     * @param canCommand another action than stop may be sent now
     * @param canStop a stop may be sent now
     */
    record Model(Player.Snapshot snapshot, boolean live, boolean unconfirmed, boolean canCommand, boolean canStop) { }

    interface Actions {
        void command(Player.Command command);
        /** The estimated position in milliseconds. */
        long position(Player.Snapshot snapshot);
    }

    private static final int TICK_MS = 500;
    /** TalkBack and a keyboard move in steps and never say when they are done. */
    private static final int SETTLE_MS = 700;

    private final View root;
    private final Actions actions;
    private final TextView noticeTitle, noticeText, track, queue, state, positionLabel, times, skipped;
    private final SeekBar seek;
    private final Button toggle, previous, next, stop;
    private final Runnable tick = this::tick, settled = this::sendSeek;
    private Model model = new Model(null, false, false, false, false);
    private boolean visible;
    /** The track that the user is moving in, or 0. */
    private long movingIn;

    PlayingScreen(View root, Actions actions) {
        this.root = root;
        this.actions = actions;
        noticeTitle = root.findViewById(R.id.notice_title);
        noticeText = root.findViewById(R.id.notice_text);
        track = root.findViewById(R.id.track);
        queue = root.findViewById(R.id.queue);
        state = root.findViewById(R.id.state);
        positionLabel = root.findViewById(R.id.position_label);
        times = root.findViewById(R.id.times);
        skipped = root.findViewById(R.id.skipped);
        seek = root.findViewById(R.id.seek);
        toggle = root.findViewById(R.id.toggle);
        previous = root.findViewById(R.id.previous);
        next = root.findViewById(R.id.next);
        stop = root.findViewById(R.id.stop);
        toggle.setOnClickListener(v -> {
            if (model.snapshot() == null) return;
            boolean playing = model.snapshot().state() == Player.State.PLAYING;
            actions.command(Player.Command.of(playing ? Player.Kind.PAUSE : Player.Kind.RESUME));
        });
        previous.setOnClickListener(v -> actions.command(Player.Command.of(Player.Kind.PREVIOUS)));
        next.setOnClickListener(v -> actions.command(Player.Command.of(Player.Kind.NEXT)));
        stop.setOnClickListener(v -> actions.command(Player.Command.of(Player.Kind.STOP)));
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

    void show(Model latest) {
        model = latest;
        var snapshot = latest.snapshot();
        var song = snapshot == null ? null : snapshot.track();
        // The track changed under the user's finger: that position means nothing now.
        if (movingIn != 0 && (song == null || song.instance() != movingIn || !latest.canCommand())) cancelSeek();
        notice(snapshot);
        text(track, song == null ? null : song.title());
        var place = snapshot == null ? null : snapshot.queue();
        text(queue, place == null ? null : root.getContext().getString(
                place.truncated() ? R.string.queue_place_cut : R.string.queue_place, place.position(), place.length()));
        boolean active = song != null && snapshot.state() != Player.State.FAILED;
        text(state, !active ? null : root.getContext().getString(!latest.live() ? R.string.state_last_known
                : snapshot.state() == Player.State.PLAYING ? R.string.state_playing : R.string.state_paused));
        positionLabel.setText(latest.live() ? R.string.position : R.string.position_last);
        boolean seekable = active && song.durationMs() != null && song.durationMs() > 0;
        shown(positionLabel, active);
        shown(times, active);
        shown(seek, seekable);
        if (seekable) seek.setMax(song.durationMs().intValue());

        boolean control = snapshot != null && snapshot.controlAllowed();
        boolean playing = active && snapshot.state() == Player.State.PLAYING;
        toggle.setText(playing ? R.string.pause : R.string.play);
        toggle.setCompoundDrawablesRelativeWithIntrinsicBounds(playing ? R.drawable.ic_pause : R.drawable.ic_play, 0, 0, 0);
        for (var button : new Button[]{toggle, previous, next}) {
            shown(button, control && active);
            enabled(button, latest.canCommand());
        }
        shown(stop, control && song != null);
        enabled(stop, latest.canStop());
        seek.setEnabled(control && latest.canCommand());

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
        position();
        schedule();
    }

    private void notice(Player.Snapshot snapshot) {
        int title = 0, body = 0;
        if (snapshot == null) { title = R.string.checking_title; body = R.string.checking_text; }
        else if (!model.live()) { title = R.string.waiting_title; body = R.string.waiting_text; }
        else if (model.unconfirmed()) { title = R.string.unconfirmed_title; body = R.string.unconfirmed_text; }
        else if (snapshot.state() == Player.State.STOPPED) { title = R.string.nothing_title; body = R.string.nothing_text; }
        else if (!snapshot.controlAllowed()) { title = R.string.view_only_title; body = R.string.view_only_text; }
        text(noticeTitle, title == 0 ? null : root.getContext().getString(title));
        text(noticeText, body == 0 ? null : root.getContext().getString(body));
    }

    private void begin() {
        var snapshot = model.snapshot();
        if (movingIn == 0 && snapshot != null && snapshot.track() != null) movingIn = snapshot.track().instance();
    }

    private void sendSeek() {
        root.removeCallbacks(settled);
        long instance = movingIn;
        movingIn = 0;
        if (instance != 0 && model.canCommand()) actions.command(Player.Command.seek(seek.getProgress(), instance));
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
        if (visible && model.live() && model.snapshot() != null && model.snapshot().state() == Player.State.PLAYING)
            root.postDelayed(tick, TICK_MS);
    }

    private void position() {
        var snapshot = model.snapshot();
        if (movingIn != 0 || snapshot == null || snapshot.track() == null) return;
        // Without a connection the estimate would run on without any evidence.
        long at = model.live() ? actions.position(snapshot) : snapshot.track().positionMs();
        seek.setProgress((int) at);
        showTimes(at);
    }

    private void showTimes(long at) {
        var song = model.snapshot() == null ? null : model.snapshot().track();
        if (song == null) return;
        String length = song.durationMs() == null
                ? root.getContext().getString(R.string.position_unknown_length) : time(song.durationMs());
        times.setText(root.getContext().getString(R.string.position_spoken, time(at), length));
        seek.setStateDescription(times.getText());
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
