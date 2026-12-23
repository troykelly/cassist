package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Player.Item;
import app.cassist.android.Player.Page;
import app.cassist.android.Player.RequestFailed;
import app.cassist.android.PlayerView.Access;
import java.util.ArrayList;
import java.util.List;
import org.junit.Test;

public final class PlayerBrowseTest extends PlayerFixture {
    private static Page page(String id, String next, String... items) {
        List<Item> list = new ArrayList<>();
        for (String item : items) list.add(new Item(item, false, "Synthetic"));
        return new Page(id, "Synthetic", list, next, false);
    }

    private void answer(Page page) { link.pages.get(link.pages.size() - 1).complete(page); }

    private void refuse(String code) {
        link.pages.get(link.pages.size() - 1).completeExceptionally(new RequestFailed(code, 0));
    }

    private List<String> items() { return view().folder().items().stream().map(Item::id).toList(); }

    private void openFirst() {
        live();
        player.openFolder(null);
        answer(page("root", "c1", "a", "b"));
    }

    @Test public void loadsPagesOnRequestOnly() {
        live();
        var first = player.openFolder(null);
        assertTrue(view().folderLoading());
        assertFalse(first.isDone());
        answer(page("root", "c1", "a", "b"));
        is(BrowseResult.LOADED, first);
        assertTrue(view().folder().more());
        assertFalse(view().folderLoading());
        assertEquals(1, link.browsed.size());
        var more = player.moreOfFolder();
        var same = player.moreOfFolder();
        answer(page("root", null, "c"));
        is(BrowseResult.LOADED, more);
        is(BrowseResult.LOADED, same);
        assertEquals(List.of("null/null", "root/c1"), link.browsed); // the root has its own identifier now
        assertEquals(List.of("a", "b", "c"), items());
        assertFalse(view().folder().more());
        is(BrowseResult.LOADED, player.moreOfFolder());
        assertEquals(2, link.browsed.size());
    }

    @Test public void anotherFolderEndsTheOldRun() {
        openFirst();
        var more = player.moreOfFolder();
        var skipped = player.openFolder("x");
        var wanted = player.openFolder("y");
        is(BrowseResult.REPLACED, more);
        is(BrowseResult.REPLACED, skipped);
        assertEquals("one request at a time", 2, link.browsed.size());
        answer(page("root", null, "late"));
        assertEquals(List.of("a", "b"), items());
        assertEquals("y/null", link.browsed.get(2));
        assertEquals(3, link.browsed.size());
        answer(page("y", null, "z"));
        is(BrowseResult.LOADED, wanted);
        assertEquals(List.of("z"), items());
    }

    @Test public void eachFailureHasItsResult() {
        openFirst();
        var gone = player.openFolder("x");
        refuse("not_found");
        is(BrowseResult.BROWSE_GONE, gone);
        assertNotNull("the old folder is still true", view().folder());
        is(BrowseResult.BROWSE_EXPIRED, player.moreOfFolder()); // but its list has ended
        assertNull(view().folder());
        access(Access.LIVE);
    }

    @Test public void aBusyOrSlowPlayerKeepsThePages() {
        openFirst();
        for (String code : new String[]{"rate_limited", "deadline_exceeded", "unavailable"}) {
            var more = player.moreOfFolder();
            refuse(code);
            is(BrowseResult.failed(code), more);
            assertEquals(List.of("a", "b"), items());
        }
        player.moreOfFolder();
        assertEquals("root/c1", link.browsed.get(4)); // the same page, when the user asks
        refuse("cursor_expired");
        assertNull(view().folder());
        access(Access.LIVE);
    }

    @Test public void aCursorEndsWithItsConnection() {
        openFirst();
        link.lose();
        is(BrowseResult.BROWSE_CLOSED, player.openFolder(null));
        advance(delay());
        goLive();
        assertEquals(List.of("a", "b"), items());
        is(BrowseResult.BROWSE_EXPIRED, player.moreOfFolder());
        assertTrue(link.browsed.isEmpty());
        assertNull(view().folder());
    }

    @Test public void anEndedWatchEndsTheNextRun() {
        openFirst();
        player.moreOfFolder();
        var next = player.openFolder("x");
        link.events.watchEnded("unavailable");
        answer(page("root", null, "c"));
        is(BrowseResult.BROWSE_CLOSED, next);
        assertEquals(2, link.browsed.size());
    }

    @Test public void pagesThatDoNotFitTogetherEndTheConnection() {
        List<Page> bad = List.of(page("other", null, "c"), page("root", null, "a"), page("root", null, "c", "c"),
                page("root", null, "root"), page("root", "c2"),
                new Page("root", "Another", List.of(), null, false), new Page("root", "Synthetic", List.of(), null, true));
        for (Page one : bad) {
            openFirst();
            var more = player.moreOfFolder();
            answer(one);
            is(BrowseResult.BROWSE_CLOSED, more);
            assertTrue(link.closing);
            access(Access.WAITING);
            noPrivateState();
            assertEquals(2000, delay());
            player.stop();
        }
    }

    @Test public void theFirstPageMustBeOfTheFolder() {
        live();
        var result = player.openFolder("x");
        answer(page("y", null, "a"));
        is(BrowseResult.BROWSE_CLOSED, result);
        access(Access.WAITING);
    }

    @Test public void aFolderHasAtMostSixteenPages() {
        live();
        player.openFolder(null);
        for (int i = 1; i < 16; i++) {
            answer(page("root", "c" + i, "item" + i));
            player.moreOfFolder();
        }
        access(Access.LIVE);
        answer(page("root", "c16", "item16"));
        assertEquals(16, link.browsed.size());
        access(Access.WAITING);
    }
}
