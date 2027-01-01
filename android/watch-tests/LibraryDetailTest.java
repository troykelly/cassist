package app.cassist.android;

import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.TimeUnit;

/** Page-local opaque hints, canonical Audio details and generation fencing. */
final class LibraryDetailTest {
    private static final String P = "ABCDEFGHIJKLMNOPQRSTUV", R = "BCDEFGHIJKLMNOPQRSTUVW", I = "CDEFGHIJKLMNOPQRSTUVWX", F = "DEFGHIJKLMNOPQRSTUVWXY";
    private static final class Wire implements LibraryBrowse.Transport {
        int requests, cancels;
        boolean refuse;
        LibraryBrowse.Request last;
        CompletableFuture<Map<String, Object>> reply;
        public CompletableFuture<Map<String, Object>> send(LibraryBrowse.Request request) {
            if (refuse) return null;
            last = request; requests++; return reply = new CompletableFuture<>();
        }
        public void cancel() { cancels++; }
        void answer(String value) throws Exception { reply.complete(WatchJson.parse(value)); }
    }
    private static String item(String id, String kind, String children) {
        return "{\"id\":\""+id+"\",\"providerId\":\""+P+"\",\"title\":\"Synthetic\",\"kind\":\""+kind+"\",\"subtitle\":null,\"durationMs\":null,\"artworkId\":null,\"children\":\""+children+"\",\"selection\":\"unsupported\"}";
    }
    private static final String ROWS = "{\"itemId\":\""+R+"\",\"providerId\":\""+P+"\",\"items\":["+item(I,"song","unsupported")+","+item(F,"folder","unsupported")+"],\"nextCursor\":null";
    private static final String DETAIL = "{\"kind\":\"emby\",\"item\":"+item(I,"song","unsupported")+",\"description\":\"Synthetic detail\",\"resume\":{\"state\":\"unavailable\"},\"chapters\":\"unsupported\",\"versions\":\"unsupported\",\"productionYear\":null,\"seriesTitle\":null,\"seasonNumber\":null,\"episodeNumber\":null,\"artists\":[\"Artist\"]}";
    private static CompletableFuture<LibraryBrowse.Page> navigate(Wire wire, LibraryBrowse browse, boolean negotiated) throws Exception {
        browse.admitAudioDetail(negotiated);
        var provider = browse.providers();
        wire.answer("{\"providers\":[{\"id\":\""+P+"\",\"kind\":\"emby\",\"label\":\"Music\",\"features\":{\"browse\":\"available\",\"search\":\"unsupported\",\"continueListening\":\"unsupported\",\"artwork\":\"unsupported\",\"resolve\":\"unsupported\"}}]}");
        var roots = browse.roots(provider.join().get(0));
        wire.answer("{\"providerId\":\""+P+"\",\"items\":["+item(R,"library","available")+"],\"nextCursor\":null}");
        return browse.children(roots.join().items().get(0));
    }
    private static String hinted(String hints) { return ROWS+",\"detailItemIds\":"+hints+"}"; }
    public static void main(String[] args) throws Exception {
        Wire wire = new Wire(); LibraryBrowse browse = new LibraryBrowse(wire);
        var loading = navigate(wire,browse,false); wire.answer(ROWS+"}");
        var base = loading.join().items().get(0); check(!browse.canOpenDetail(base)); reject(browse.detail(base)); check(wire.requests==3);
        loading = navigate(wire,browse,true); wire.answer(hinted("[\""+I+"\"]"));
        var rows = loading.join().items(); var song = rows.get(0);
        check(browse.canOpenDetail(song) && !browse.canOpenDetail(rows.get(1)) && !browse.canOpenDetail(base));
        reject(browse.detail(base)); reject(browse.detail(rows.get(1))); check(wire.requests==6);
        wire.refuse = true;
        check(browse.detail(song).isCompletedExceptionally());
        check(wire.requests == 6 && browse.canOpenDetail(song));
        wire.refuse = false;
        var detail = browse.detail(song); check(wire.last.op().equals("library.detail") && wire.last.body().equals("{\"itemId\":\""+I+"\"}"));
        wire.answer(DETAIL); check(detail.join().artists().equals(java.util.List.of("Artist")));
        var stale = browse.detail(song); browse.reset(); wire.answer(DETAIL); reject(stale); check(!browse.canOpenDetail(song)); check(wire.cancels==1);
        for (String invalid : new String[]{ROWS+"}",hinted("[\""+I+"\",\""+I+"\"]"),hinted("[\""+F+"\"]"),hinted("[\""+R+"\"]")}) {
            loading = navigate(wire,browse,true); wire.answer(invalid); reject(loading);
            int before = wire.requests;
            reject(browse.detail(song)); reject(browse.more()); check(wire.requests == before);
            var refreshed = browse.refresh();
            check(wire.requests == before + 1 && wire.last.body().equals("{\"itemId\":\""+R+"\"}"));
            wire.answer(hinted("[]")); check(!browse.canOpenDetail(refreshed.join().items().get(0)));
        }
        loading = navigate(wire,browse,false); wire.answer(hinted("[]")); reject(loading);
        for (String invalid : new String[]{DETAIL.replace("\"unavailable\"","\"confirmed\""),DETAIL.replace("\"item\":","\"path\":\"private\",\"item\":"),DETAIL.replace(I,F),DETAIL.replace("\"selection\":\"unsupported\"","\"selection\":\"available\"")}) {
            loading = navigate(wire,browse,true); wire.answer(hinted("[\""+I+"\"]"));
            song = loading.join().items().get(0);
            detail = browse.detail(song); wire.answer(invalid); reject(detail);
            int before = wire.requests;
            check(!browse.canOpenDetail(song)); reject(browse.detail(song)); check(wire.requests == before);
            var back = browse.back();
            check(wire.requests == before + 1 && wire.last.body().equals("{\"providerId\":\""+P+"\"}"));
            wire.answer("{\"providerId\":\""+P+"\",\"items\":[],\"nextCursor\":null}"); back.join();
        }
        loading = navigate(wire,browse,true); wire.answer(hinted("[\""+I+"\"]"));
        song=loading.join().items().get(0); detail=browse.detail(song); wire.reply.completeExceptionally(new SessionWatch.End("not_found"));
        reject(detail); check(!browse.canOpenDetail(song)); reject(browse.detail(song));
        loading = navigate(wire,browse,true);
        wire.answer(hinted("[\""+I+"\",\""+F+"\"]").replace("\"folder\"", "\"song\""));
        rows = loading.join().items(); song = rows.get(0);
        detail = browse.detail(song); wire.answer(DETAIL.replace(I,F)); reject(detail);
        check(!browse.canOpenDetail(song) && browse.canOpenDetail(rows.get(1)));
        var cancelled = browse.detail(rows.get(1)); check(cancelled.cancel(false));
        wire.answer(DETAIL.replace(I,F));
        check(!browse.canOpenDetail(rows.get(1)) && cancelled.isCancelled() && wire.cancels == 2);
        var refill = browse.refresh();
        check(wire.last.body().equals("{\"itemId\":\""+R+"\"}"));
        wire.answer(hinted("[\""+I+"\",\""+F+"\"]").replace("\"folder\"", "\"song\""));
        rows = refill.get(3, TimeUnit.SECONDS).items();
        var closing = browse.detail(rows.get(1)); browse.close(); wire.answer(DETAIL.replace(I,F)); reject(closing);
        check(!browse.canOpenDetail(rows.get(1)));
        reject(browse.detail(song)); reject(browse.refresh()); reject(browse.back());
        System.out.println("Audio detail negotiation, page hints, closed projection and stale generation passed");
    }
    private static void reject(CompletableFuture<?> result) {
        try { result.join(); throw new AssertionError("Expected rejection"); } catch (CompletionException expected) { }
    }
    private static void check(boolean ok) { if (!ok) throw new AssertionError("Detail invariant failed"); }
}
