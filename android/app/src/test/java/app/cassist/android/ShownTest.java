package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import android.view.View;
import app.cassist.android.PlayerView.Access;
import app.cassist.android.Shown.Network;
import app.cassist.android.Shown.Press;
import java.util.List;
import org.junit.Test;

/** One table: a state of the player, and what the screens make of it. */
public final class ShownTest {
    private static Player.Snapshot snapshot(Player.State state, boolean control) {
        var track = state == Player.State.STOPPED ? null : new Player.Track(7, "Made up", 1000, 0, 60_000L);
        return new Player.Snapshot(state, control, track, null, null, state == Player.State.FAILED ? "output_failed" : null, 0);
    }

    private static final Player.Snapshot PLAYING = snapshot(Player.State.PLAYING, true), STOPPED = snapshot(Player.State.STOPPED, true),
            FAILED = snapshot(Player.State.FAILED, true);

    /** A live player, unless a test says otherwise. */
    private static PlayerView view(Access access, Player.Snapshot snapshot, boolean unconfirmed, boolean viewOnly, boolean running) {
        boolean live = access == Access.LIVE;
        return new PlayerView(access, snapshot, null, false, unconfirmed, viewOnly, live, live, running);
    }

    private static PlayerView live(Player.Snapshot snapshot) { return view(Access.LIVE, snapshot, false, false, false); }
    private static Shown shown(PlayerView view) { return Shown.of(view, null, Network.FOUND); }

    @Test public void theNoticeFollowsTheConnectionFirst() {
        for (var last : new Player.Snapshot[]{null, PLAYING, STOPPED, FAILED}) {
            var waiting = shown(view(Access.WAITING, last, false, false, false));
            assertEquals(R.string.waiting_title, waiting.title());
            assertTrue(waiting.problem() && waiting.offline() && waiting.reconnect());
            var connecting = shown(view(Access.CONNECTING, last, false, false, false));
            assertEquals(R.string.checking_title, connecting.title());
            assertFalse(connecting.problem() || connecting.offline() || connecting.reconnect());
            var lost = Shown.of(view(Access.CONNECTING, last, false, false, false), null, Network.NONE);
            assertEquals(R.string.no_network_title, lost.title());
            assertTrue(lost.offline() && lost.reconnect());
        }
    }

    @Test public void theNoticeOfALivePlayer() {
        assertEquals(0, shown(live(PLAYING)).title());
        assertEquals(R.string.nothing_text, shown(live(STOPPED)).text());
        assertEquals(R.string.failed_output, shown(live(FAILED)).text());
        assertTrue(shown(live(FAILED)).problem());
        assertEquals(R.string.unconfirmed_title, shown(view(Access.LIVE, PLAYING, true, false, false)).title());
    }

    @Test public void theBarKeepsItsPlaceWhileTheLengthIsUnknown() {
        for (var state : new Player.State[]{Player.State.PLAYING, Player.State.PAUSED}) {
            for (Long length : new Long[]{null, 0L}) {
                var track = new Player.Track(7, "Made up", 0, 0, length);
                assertEquals(Shown.Bar.WAITING, Shown.bar(new Player.Snapshot(state, true, track, null, null, null, 0)));
            }
            assertEquals(Shown.Bar.THERE, Shown.bar(snapshot(state, true)));
        }
        for (var none : new Player.Snapshot[]{null, STOPPED, FAILED}) assertEquals(Shown.Bar.NONE, Shown.bar(none));
        assertEquals("GONE would move the buttons, and a second tap on Next could hit Stop", View.INVISIBLE, Shown.Bar.WAITING.visibility);
    }

    @Test public void aRunningCommandKeepsTheButtonsInPlace() {
        assertEquals(Press.READY, shown(live(PLAYING)).transport());
        var busy = shown(view(Access.LIVE, PLAYING, false, false, true));
        assertEquals("not disabled, or the focus would jump to Stop", Press.BUSY, busy.transport());
        assertEquals(Press.READY, busy.stop());
        assertEquals(Press.DISABLED, shown(view(Access.WAITING, PLAYING, false, false, false)).transport());
        assertEquals(Press.HIDDEN, shown(live(FAILED)).transport());
    }

    @Test public void stopIsThereWhileAPlayMayStillWait() {
        assertEquals(Press.HIDDEN, shown(live(STOPPED)).stop());
        for (var open : new PlayerView[]{view(Access.LIVE, STOPPED, false, false, true), view(Access.LIVE, STOPPED, true, false, false)}) {
            assertEquals(Press.READY, shown(open).stop());
            assertTrue(shown(open).cancel());
        }
        assertFalse("then the usual Stop is there", shown(view(Access.LIVE, PLAYING, false, false, true)).cancel());
        assertEquals(Press.READY, shown(live(FAILED)).stop());
    }

    @Test public void viewOnlyOffersAndPromisesNothing() {
        var stopped = shown(view(Access.LIVE, snapshot(Player.State.STOPPED, false), false, true, true));
        assertEquals(R.string.nothing_view_only, stopped.text());
        assertFalse(stopped.chooseFirst() || stopped.cancel());
        var playing = view(Access.LIVE, snapshot(Player.State.PLAYING, false), false, true, false);
        assertEquals(R.string.view_only_title, shown(playing).title());
        assertEquals(Press.HIDDEN, shown(playing).transport());
        assertEquals(Press.HIDDEN, shown(playing).stop());
        assertEquals(Press.HIDDEN, Shown.play(playing));
    }

    @Test public void onlyTheRulesSayWhetherAnActionIsUnconfirmed() {
        assertEquals("settled meanwhile", 0, Shown.of(live(PLAYING), CommandResult.COMMAND_UNCONFIRMED, Network.FOUND).answer());
        assertEquals("the notice says it", 0, Shown.of(view(Access.LIVE, PLAYING, true, false, false), null, Network.FOUND).answer());
        assertEquals("the notice says something else", R.string.unconfirmed_text,
                Shown.of(view(Access.WAITING, PLAYING, true, false, false), null, Network.FOUND).answer());
        assertEquals(R.string.answer_track_changed, Shown.of(live(PLAYING), CommandResult.TRACK_CHANGED, Network.FOUND).answer());
    }

    private static PlayerView folder(Access access, boolean loading, boolean viewOnly, boolean truncated, Player.Item... items) {
        return new PlayerView(access, PLAYING, new PlayerView.Folder("a", "Made up", List.of(items), truncated, false), loading,
                false, viewOnly, !viewOnly, !viewOnly, false);
    }

    @Test public void theLineBelowAFolder() {
        var track = new Player.Item("t", false, "Made up");
        var plain = folder(Access.LIVE, false, false, false, track);
        assertEquals(0, line(plain, null, null));
        assertEquals(R.string.browse_loading, line(folder(Access.LIVE, true, false, false, track), null, null));
        assertEquals(R.string.waiting_title, line(folder(Access.WAITING, true, false, false, track), null, null));
        assertEquals(R.string.answer_started, line(plain, CommandResult.ACCEPTED, null));
        assertEquals(R.string.answer_not_playable, line(plain, CommandResult.NOT_PLAYABLE, BrowseResult.BROWSE_BUSY));
        assertEquals(R.string.browse_busy, line(plain, null, BrowseResult.BROWSE_BUSY));
        assertEquals(R.string.browse_empty, line(folder(Access.LIVE, false, false, false), null, null));
        assertEquals(R.string.browse_cut, line(folder(Access.LIVE, false, false, true, track), null, null));
        assertEquals(R.string.view_only_text, line(folder(Access.LIVE, false, true, false, track), null, null));
        assertEquals("only folders", 0, line(folder(Access.LIVE, false, true, false, new Player.Item("f", true, "Made up")), null, null));
        var failed = new PlayerView(Access.LIVE, FAILED, plain.folder(), false, false, false, true, true, false);
        var now = shown(failed);
        assertEquals("accepted, and failed since", R.string.failed_output, now.folderText(failed, CommandResult.ACCEPTED, null, null));
        assertEquals("the failure of the track before", R.string.answer_started,
                now.folderText(failed, CommandResult.ACCEPTED, Shown.failure(failed), null));
        var bare = new PlayerView(Access.LIVE, new Player.Snapshot(Player.State.FAILED, true, null, null, null, "internal", 0),
                plain.folder(), false, false, false, true, true, false);
        assertEquals("without a track", R.string.failed_unexpected, line(bare, CommandResult.ACCEPTED, null));
    }

    private static int line(PlayerView view, CommandResult result, BrowseResult problem) {
        return Shown.of(view, result, Network.FOUND).folderText(view, result, null, problem);
    }

    @Test public void aNewAnswerCountsMoreThanAnOldUnknownOne() {
        var open = view(Access.LIVE, PLAYING, true, false, false);
        var busy = Shown.of(open, CommandResult.COMMAND_BUSY, Network.FOUND);
        assertEquals(R.string.unconfirmed_title, busy.title());
        assertEquals(R.string.answer_busy, busy.answer());
        assertEquals(R.string.answer_busy, line(open, CommandResult.COMMAND_BUSY, null));
        assertEquals(R.string.browse_gone, line(open, null, BrowseResult.BROWSE_GONE));
        assertEquals(R.string.unconfirmed_text, line(open, null, null));
    }

    @Test public void searchingForTheNetworkIsNoConnectionProblemYet() {
        for (var access : new Access[]{Access.CONNECTING, Access.WAITING, Access.NO_ANSWER}) {
            var searching = Shown.of(view(access, PLAYING, false, false, false), null, Network.SEARCHING);
            assertEquals(R.string.searching_title, searching.title());
            assertFalse(searching.problem() || searching.offline() || searching.reconnect());
        }
    }
}
