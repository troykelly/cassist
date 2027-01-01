package app.cassist.android;

import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.TimeUnit;

/** Adapter-only validation and cancellation, independent of engine feature advertisement. */
final class LibraryBrowseTest {
    private static final String P = "ABCDEFGHIJKLMNOPQRSTUV", I = "BCDEFGHIJKLMNOPQRSTUVW";
    private static final String CHILD = "CDEFGHIJKLMNOPQRSTUVWX";
    private static final class Wire implements LibraryBrowse.Transport {
        int requests, cancels;
        boolean refuse, failImmediately;
        Map<String, Object> immediate;
        LibraryBrowse.Request last;
        CompletableFuture<Map<String, Object>> reply;
        public CompletableFuture<Map<String, Object>> send(LibraryBrowse.Request request) {
            if (refuse) return null;
            if (failImmediately) return CompletableFuture.failedFuture(new java.io.IOException("Synthetic page error"));
            last = request; requests++;
            return reply = immediate == null ? new CompletableFuture<>() : CompletableFuture.completedFuture(immediate);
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
        localRefusal();
        cancelledContinuation();
        cancelledDelivery();
        malformedRootsAndBack();
        artworkReferences();
        System.out.println("Library pane validation and fencing checks passed");
    }

    private static void localRefusal() throws Exception {
        Wire wire = new Wire(); LibraryBrowse browse = new LibraryBrowse(wire);
        var providers = browse.providers(); wire.answer(provider("available"));
        var provider = providers.join().get(0);
        var child = openChildren(browse, wire, provider);
        int before = wire.requests;
        wire.refuse = true;
        reject(browse.refresh()); reject(browse.more()); reject(browse.children(child));
        reject(browse.roots(provider)); reject(browse.providers()); reject(browse.back());
        check(wire.requests == before);
        wire.refuse = false;
        var nested = browse.children(child);
        check(wire.last.body().equals("{\"itemId\":\"" + CHILD + "\"}"));
        wire.answer(children(CHILD)); check(nested.isDone()); nested.join();
        wire.failImmediately = true;
        reject(browse.back()); // A failed future is still admission, unlike refusal.
        wire.failImmediately = false;
        wire.immediate = WatchJson.parse(children(I));
        var refresh = browse.refresh();
        check(wire.last.body().equals("{\"itemId\":\"" + I + "\"}"));
        check(refresh.isDone() && refresh.join().more());
    }

    private static void cancelledContinuation() throws Exception {
        Wire wire = new Wire(); LibraryBrowse browse = new LibraryBrowse(wire);
        var old = openChildren(browse, wire);
        var pending = browse.more();
        check(pending.cancel(false));
        wire.answer(children(I).replace(item(CHILD), item(P)).replace("\"next\"", "\"later\""));
        check(pending.isCancelled());
        int before = wire.requests;
        reject(browse.more()); reject(browse.children(old));
        var refreshed = browse.refresh();
        check(wire.requests == before + 1 && wire.last.body().equals("{\"itemId\":\"" + I + "\"}"));
        check(wire.cancels == 1);
        wire.answer(children(I)); check(refreshed.get(3, TimeUnit.SECONDS).more());
    }

    private static void cancelledDelivery() throws Exception {
        Wire wire = new Wire(); LibraryBrowse browse = new LibraryBrowse(wire);
        openChildren(browse, wire);
        var delivery = browse.deliver(browse.more());
        check(delivery.cancel(false) && wire.cancels == 1);
        wire.answer(children(I).replace(item(CHILD), item(P)).replace("\"next\"", "\"later\""));
        check(delivery.isCancelled());
        reject(browse.more());
        var refresh = browse.refresh(); wire.answer(children(I)); check(refresh.get(3, TimeUnit.SECONDS).more());

        var obsolete = browse.deliver(browse.more());
        var late = wire.reply;
        browse.reset();
        openChildren(browse, wire);
        var current = browse.deliver(browse.more());
        int before = wire.requests;
        check(obsolete.cancel(false) && wire.cancels == 2 && wire.requests == before);
        late.complete(WatchJson.parse(children(I)));
        wire.answer(children(I).replace(item(CHILD), item(P)).replace("\"next\"", "\"later\""));
        check(current.get(3, TimeUnit.SECONDS).more());
        var next = browse.more();
        check(wire.last.after().equals("later") && wire.requests == before + 1);
        wire.answer("{\"providerId\":\"" + P + "\",\"itemId\":\"" + I + "\",\"items\":[],\"nextCursor\":null}");
        check(!next.get(3, TimeUnit.SECONDS).more());
    }

    private static void artworkReferences() throws Exception {
        Wire wire = new Wire(); LibraryBrowse browse = new LibraryBrowse(wire);
        var providers = browse.providers(); wire.answer(provider("available"));
        var selected = providers.join().get(0);
        var page = browse.roots(selected);
        wire.answer(artworkPage(I, "\"" + "A".repeat(22) + "\""));
        var previous = page.join().items().get(0);
        check(previous.title().equals("Books") && wire.requests == 2);

        for (String invalid : new String[]{"\"" + "A".repeat(21) + "\"", "\"" + "A".repeat(44) + "\"",
                "42", "\"https://art.example.invalid/cover\""}) {
            var continuation = browse.more();
            wire.answer(artworkPage(CHILD, invalid));
            reject(continuation);
            int before = wire.requests;
            reject(browse.children(previous)); reject(browse.more());
            check(wire.requests == before);
            var refresh = browse.refresh();
            wire.answer(artworkPage(I, "\"" + "Z".repeat(39) + "z0-_\""));
            previous = refresh.join().items().get(0);
            check(previous.title().equals("Books") && wire.requests == before + 1);
        }

        var late = browse.more();
        browse.reset();
        wire.answer(artworkPage(CHILD, "\"" + "A".repeat(22) + "\""));
        reject(late);
        int before = wire.requests;
        reject(browse.children(previous)); reject(browse.more()); reject(browse.roots(selected));
        check(wire.requests == before && wire.cancels == 1);
    }

    private static String artworkPage(String id, String reference) {
        return "{\"providerId\":\"" + P + "\",\"items\":[" + item(id).replace("\"artworkId\":null", "\"artworkId\":" + reference)
                + "],\"nextCursor\":" + (id.equals(I) ? "\"next\"" : "null") + "}";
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
        return openChildren(browse, wire, providers.join().get(0));
    }
    private static LibraryBrowse.Item openChildren(LibraryBrowse browse, Wire wire, LibraryBrowse.Provider provider) throws Exception {
        var roots = browse.roots(provider);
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
        check(result.isCompletedExceptionally());
        try { result.join(); throw new AssertionError("Expected rejection"); } catch (CompletionException expected) { }
    }
    private static void check(boolean ok) { if (!ok) throw new AssertionError("Library pane invariant failed"); }
}
