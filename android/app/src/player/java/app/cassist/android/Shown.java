package app.cassist.android;

import android.view.View;
import java.util.List;
import java.util.Objects;

/**
 * What the player screens show and allow, decided from the state alone. Texts are resources, 0 is none.
 *
 * @param problem the notice is about something that is wrong, not just information
 * @param offline there is no connection now, and none is just being made
 * @param cancel Stop is offered although nothing plays: a play may still wait at the player
 * @param chooseFirst choosing music is the most useful next step
 */
record Shown(int title, int text, boolean problem, boolean offline, int answer, Press transport, Press stop,
             boolean cancel, boolean choose, boolean chooseFirst, boolean reconnect) {
    /**
     * BUSY is over soon, DISABLED needs a connection. Such a button keeps its place and the focus of a
     * keyboard, looks dimmed and does nothing. Without this, the focus would jump to Stop.
     */
    enum Press { HIDDEN, DISABLED, BUSY, READY }

    /** WAITING: there is a track, but its length comes only a moment later. The bar keeps its place, so that no button moves. */
    enum Bar {
        NONE(View.GONE), WAITING(View.INVISIBLE), THERE(View.VISIBLE);
        final int visibility;
        Bar(int visibility) { this.visibility = visibility; }
    }

    static Bar bar(Player.Snapshot snapshot) {
        if (snapshot == null || snapshot.track() == null || snapshot.state() == Player.State.FAILED) return Bar.NONE;
        Long length = snapshot.track().durationMs();
        return length == null || length <= 0 ? Bar.WAITING : Bar.THERE;
    }

    /** The network that leads to the player. */
    enum Network { FOUND, SEARCHING, NONE }

    static Shown of(PlayerView view, CommandResult result, Network network) {
        boolean withoutNetwork = network == Network.NONE;
        var snapshot = view.snapshot();
        var state = snapshot == null ? null : snapshot.state();
        boolean stale = view.stale(), viewOnly = view.viewOnly();
        boolean song = snapshot != null && snapshot.track() != null, active = song && state != Player.State.FAILED;
        boolean offline = withoutNetwork || network == Network.FOUND && view.access() == PlayerView.Access.WAITING;
        int title = 0, text = 0;
        boolean problem = false;
        // First whether we know anything, then what we know.
        if (withoutNetwork) { title = R.string.no_network_title; text = R.string.no_network_text; problem = true; }
        else if (network == Network.SEARCHING) { title = R.string.searching_title; text = R.string.searching_text; }
        else if (offline) { title = R.string.waiting_title; text = R.string.waiting_text; problem = true; }
        else if (stale || snapshot == null) { title = R.string.checking_title; text = R.string.checking_text; }
        else if (view.unconfirmed()) { title = R.string.unconfirmed_title; text = R.string.unconfirmed_text; problem = true; }
        else if (state == Player.State.FAILED) { title = R.string.failed_title; text = Texts.failure(snapshot.error()); problem = true; }
        else if (state == Player.State.STOPPED) { title = R.string.nothing_title; text = viewOnly ? R.string.nothing_view_only : R.string.nothing_text; }
        else if (viewOnly) { title = R.string.view_only_title; text = R.string.view_only_text; }

        // The runtime knows when an unknown outcome is settled; the answer to one command does not.
        int answer = result == null || result == CommandResult.COMMAND_UNCONFIRMED ? 0 : Texts.command(result);
        if (view.unconfirmed() && answer == 0) answer = title == R.string.unconfirmed_title ? 0 : R.string.unconfirmed_text;

        boolean open = view.commandRunning() || view.unconfirmed();
        boolean cancel = !viewOnly && view.stopAllowed() && open && !song;
        var press = stale ? Press.DISABLED : view.commandsAllowed() && !view.commandRunning() ? Press.READY : Press.BUSY;
        var stop = viewOnly || !song && !cancel ? Press.HIDDEN : view.stopAllowed() ? Press.READY
                : stale ? Press.DISABLED : Press.BUSY;
        return new Shown(title, text, problem, offline, answer, active && !viewOnly ? press : Press.HIDDEN, stop, cancel,
                snapshot != null && !stale, !viewOnly && !active, offline);
    }

    /** The one line of text below a folder, which is never scrolled away. */
    int folderText(PlayerView view, CommandResult result, Failure before, BrowseResult problemOfList) {
        if (view.stale()) return title;
        if (view.folderLoading()) return R.string.browse_loading;
        if (result == CommandResult.ACCEPTED)
            return title == R.string.failed_title && !Objects.equals(failure(view), before) ? text : R.string.answer_started;
        if (answer != 0) return answer;
        if (problemOfList != null) return Texts.browse(problemOfList);
        if (view.unconfirmed()) return R.string.unconfirmed_text;
        var folder = view.folder();
        if (folder == null) return 0;
        if (folder.items().isEmpty()) return R.string.browse_empty;
        if (folder.truncated() && !folder.more()) return R.string.browse_cut;
        return view.viewOnly() && tracks(folder.items()) ? R.string.view_only_text : 0;
    }

    /** The player can also fail without a track; that is 0. */
    record Failure(long track, String error) { }

    /** The failure that is shown, or null. */
    static Failure failure(PlayerView view) {
        var snapshot = view.snapshot();
        if (snapshot == null || snapshot.state() != Player.State.FAILED) return null;
        return new Failure(snapshot.track() == null ? 0 : snapshot.track().instance(), snapshot.error());
    }

    static Press play(PlayerView view) {
        return view.viewOnly() ? Press.HIDDEN : view.stale() ? Press.DISABLED
                : view.commandsAllowed() && !view.commandRunning() ? Press.READY : Press.BUSY;
    }

    static boolean tracks(List<Player.Item> items) { return items.stream().anyMatch(item -> !item.folder()); }

    /** After these the same folder can be opened again. After others its identifier may be unknown. */
    static boolean canReopen(BrowseResult problem) {
        return problem == BrowseResult.BROWSE_EXPIRED || problem == BrowseResult.BROWSE_BUSY
                || problem == BrowseResult.BROWSE_SLOW || problem == BrowseResult.BROWSE_CLOSED;
    }
}
