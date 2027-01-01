package app.cassist.android;

import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;

/** Adapter-only validation and cancellation, independent of engine feature advertisement. */
final class LibraryBrowseTest {
    private static final String P = "ABCDEFGHIJKLMNOPQRSTUV", I = "BCDEFGHIJKLMNOPQRSTUVW";
    private static final String CHILD = "CDEFGHIJKLMNOPQRSTUVWX";
    private static final class Wire implements LibraryBrowse.Transport {
        int requests, cancels;
        LibraryBrowse.Request last;
        CompletableFuture<Map<String, Object>> reply;
        public CompletableFuture<Map<String, Object>> send(LibraryBrowse.Request request) {
            last = request; requests++; return reply = new CompletableFuture<>();
        }
        public void cancel() { cancels++; }
        void answer(String value) throws Exception { reply.complete(WatchJson.parse(value)); }
    }
    public static void main(String[] args) throws Exception {
        Wire wire = new Wire(); LibraryBrowse browse = new LibraryBrowse(wire);
        var unavailable = browse.providers(); wire.answer(provider("unavailable"));
        reject(browse.roots(unavailable.join().get(0))); check(wire.requests == 1);
        var loading = browse.providers(); browse.reset(); wire.answer(provider("available")); reject(loading);
        check(wire.cancels == 1);
        var visible = browse.providers(); wire.answer(provider("available")); var row = visible.join().get(0);
        var roots = browse.roots(row);
        wire.answer("{\"providerId\":\"" + P + "\",\"items\":[{\"id\":\"" + I + "\",\"providerId\":\"" + P + "\",\"kind\":\"library\",\"title\":\"Books\",\"subtitle\":null,\"durationMs\":null,\"artworkId\":null,\"children\":\"available\",\"selection\":\"unsupported\"}],\"nextCursor\":null}");
        var root = roots.join().items().get(0);
        var child = browse.children(root); check(wire.last.body().equals("{\"itemId\":\"" + I + "\"}"));
        wire.answer("{\"providerId\":\"" + P + "\",\"itemId\":\"" + P + "\",\"items\":[],\"nextCursor\":null}");
        reject(child); reject(browse.children(root)); reject(browse.more());
        browse.close(); reject(browse.providers()); check(wire.requests == 5);
        malformedContinuation();
        malformedRootsAndBack();
        System.out.println("Library pane validation and fencing checks passed");
    }
    private static void malformedContinuation() throws Exception {
        Wire wire = new Wire(); LibraryBrowse browse = new LibraryBrowse(wire);
        var oldChild = openChildren(browse, wire);
        var pending = browse.more();
        check(wire.last.body().equals("{\"itemId\":\"" + I + "\",\"after\":\"next\"}"));
        wire.answer(children(P)); // Wrong parent.
        reject(pending);
        var before = wire.requests;
        reject(browse.more());
        reject(browse.children(oldChild));
        check(wire.requests == before);
        var fresh = browse.refresh();
        check(wire.requests == before + 1);
        check(wire.last.body().equals("{\"itemId\":\"" + I + "\"}"));
        wire.answer(children(I));
        check(fresh.join().more()); // Same ID is allowed on a fresh traversal.

        var late = browse.more();
        var oldReply = wire.reply;
        browse.reset();
        var current = openChildren(browse, wire);
        oldReply.complete(WatchJson.parse(children(P)));
        reject(late);
        var staleChild = fresh.join().items().get(0);
        before = wire.requests;
        reject(browse.children(staleChild));
        check(wire.requests == before);
        var navigation = browse.children(current);
        check(wire.last.body().equals("{\"itemId\":\"" + CHILD + "\"}"));
        wire.answer(children(CHILD));
        navigation.join();
    }

    private static void malformedRootsAndBack() throws Exception {
        Wire wire = new Wire(); LibraryBrowse browse = new LibraryBrowse(wire);
        var providers = browse.providers(); wire.answer(provider("available"));
        var roots = browse.roots(providers.join().get(0));
        wire.answer("{\"providerId\":\"" + I + "\",\"items\":[],\"nextCursor\":null}");
        reject(roots); reject(browse.more()); reject(browse.back());
        check(wire.requests == 2);
        var retry = browse.refresh();
        check(wire.requests == 3 && wire.last.op().equals("library.roots"));
        check(wire.last.body().equals("{\"providerId\":\"" + P + "\"}"));
        String head = "{\"providerId\":\"" + P + "\",\"items\":[" + item(I) + "],\"nextCursor\":null}";
        wire.answer(head);
        var page = browse.children(retry.join().items().get(0)); wire.answer(children(I));
        var next = browse.children(page.join().items().get(0)); wire.answer(children(I));
        reject(next);
        var back = browse.back();
        check(wire.last.body().equals("{\"itemId\":\"" + I + "\"}"));
        wire.answer(children(I)); check(back.join().more());
        back = browse.back();
        check(wire.last.body().equals("{\"providerId\":\"" + P + "\"}"));
        wire.answer(head); check(back.join().items().size() == 1);
        reject(browse.back()); check(wire.requests == 7);
    }

    private static LibraryBrowse.Item openChildren(LibraryBrowse browse, Wire wire) throws Exception {
        var providers = browse.providers(); wire.answer(provider("available"));
        var roots = browse.roots(providers.join().get(0));
        wire.answer("{\"providerId\":\"" + P + "\",\"items\":[" + item(I) + "],\"nextCursor\":null}");
        var children = browse.children(roots.join().items().get(0));
        wire.answer(children(I));
        return children.join().items().get(0);
    }
    private static String children(String parent) {
        return "{\"providerId\":\"" + P + "\",\"itemId\":\"" + parent + "\",\"items\":[" +
                (parent.equals(CHILD) ? "" : item(CHILD)) + "],\"nextCursor\":\"next\"}";
    }
    private static String item(String id) {
        return "{\"id\":\"" + id + "\",\"providerId\":\"" + P + "\",\"kind\":\"folder\",\"title\":\"Books\",\"subtitle\":null,\"durationMs\":null,\"artworkId\":null,\"children\":\"available\",\"selection\":\"unsupported\"}";
    }
    private static String provider(String feature) {
        return "{\"providers\":[{\"id\":\"" + P + "\",\"kind\":\"audiobookshelf\",\"label\":\"Books\",\"features\":{\"browse\":\"" + feature + "\",\"search\":\"unsupported\",\"continueListening\":\"unsupported\",\"artwork\":\"unsupported\",\"resolve\":\"unsupported\"}}]}";
    }
    private static void reject(CompletableFuture<?> result) {
        try { result.join(); throw new AssertionError("Expected rejection"); } catch (CompletionException expected) { }
    }
    private static void check(boolean ok) { if (!ok) throw new AssertionError("Library pane invariant failed"); }
}
