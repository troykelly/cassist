package app.cassist.android;

import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;

/** Adapter-only validation and cancellation, independent of engine feature advertisement. */
final class LibraryBrowseTest {
    private static final String P = "ABCDEFGHIJKLMNOPQRSTUV", I = "BCDEFGHIJKLMNOPQRSTUVW";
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
        System.out.println("Library pane validation and fencing checks passed");
    }
    private static String provider(String feature) {
        return "{\"providers\":[{\"id\":\"" + P + "\",\"kind\":\"audiobookshelf\",\"label\":\"Books\",\"features\":{\"browse\":\"" + feature + "\",\"search\":\"unsupported\",\"continueListening\":\"unsupported\",\"artwork\":\"unsupported\",\"resolve\":\"unsupported\"}}]}";
    }
    private static void reject(CompletableFuture<?> result) {
        try { result.join(); throw new AssertionError("Expected rejection"); } catch (CompletionException expected) { }
    }
    private static void check(boolean ok) { if (!ok) throw new AssertionError("Library pane invariant failed"); }
}
