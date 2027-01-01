package app.cassist.android;

import static app.cassist.android.WatchJson.*;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.function.BooleanSupplier;

/** A single bounded browse pane on the foreground direct connection. No prefetch or stored refs. */
final class LibraryBrowse {
    private static final String REF = "[A-Za-z0-9_-]{22,43}";
    private static final String CURSOR = "[A-Za-z0-9_-]{1,128}";
    private static final String FEATURES = "[a-z][a-z0-9_]{0,63}";
    record Provider(String id, String kind, String label, boolean browse) {}
    record Item(String id, String provider, String kind, String title, String subtitle, Long durationMs, boolean children) {}
    record Page(List<Item> items, boolean more) {}
    record AudioDetail(Item item, String description, Long productionYear, String seriesTitle,
                       Long seasonNumber, Long episodeNumber, List<String> artists) {}
    record Request(String op, String body, String provider, String parent, String after) {}
    interface Transport {
        // null means no credit was reserved. Even an already failed future denotes an admitted read.
        CompletableFuture<Map<String, Object>> send(Request request);
        void cancel();
    }
    private final Transport transport;
    private final BooleanSupplier leaseLive;
    private boolean closed, busy, audioDetail;
    private long generation;
    private List<Provider> providers = Collections.emptyList();
    private List<Item> rows = Collections.emptyList();
    private String provider, parent, cursor;
    private final HashSet<String> usedCursors = new HashSet<>();
    private final HashSet<String> seenIds = new HashSet<>();
    private final HashSet<String> detailIds = new HashSet<>();
    private final ArrayList<Item> ancestors = new ArrayList<>();

    LibraryBrowse(Transport transport) { this(transport, () -> true); }
    LibraryBrowse(Transport transport, BooleanSupplier leaseLive) { this.transport = transport; this.leaseLive = leaseLive; }

    synchronized void admitAudioDetail(boolean admitted) { if (!closed) audioDetail = admitted; }

    synchronized boolean canOpenDetail(Item selected) {
        return !closed && leaseLive.getAsBoolean() && audioDetail && selected != null && !busy && detailIds.contains(selected.id())
                && rows.stream().anyMatch(row -> row == selected);
    }

    synchronized CompletableFuture<AudioDetail> detail(Item selected) {
        if (!canOpenDetail(selected)) return refused();
        var reply = transport.send(new Request("library.detail", "{\"itemId\":\"" + selected.id() + "\"}",
                selected.provider(), selected.id(), null));
        if (reply == null) return refused();
        busy = true;
        long own = ++generation;
        return expose(reply.handle((value, error) -> {
                    synchronized (this) {
                        requireCurrent(own);
                        busy = false;
                        if (error == null) {
                            try { return decodeDetail(selected, value); }
                            catch (IOException invalid) { error = invalid; }
                        }
                        // A rejected detail retires only the selected hint, not its validated page.
                        detailIds.remove(selected.id());
                        throw new java.util.concurrent.CompletionException(error);
                    }
                }), own);
    }

    synchronized CompletableFuture<List<Provider>> providers() {
        if (closed || busy) return refused();
        var reply = transport.send(new Request("library.providers", "{}", null, null, null));
        if (reply == null) return refused();
        clear();
        busy = true;
        long own = ++generation;
        return expose(reply.handle((value, error) -> {
                    synchronized (this) {
                        requireCurrent(own);
                        busy = false;
                        if (error != null) throw new java.util.concurrent.CompletionException(error);
                        providers = checked(() -> decodeProviders(value));
                        return providers;
                    }
                }), own);
    }

    synchronized CompletableFuture<Page> roots(Provider selected) {
        if (closed || busy || providers.stream().noneMatch(row -> row == selected && row.browse())) return refused();
        return page(selected.id(), null, null, ancestors::clear);
    }

    synchronized CompletableFuture<Page> children(Item selected) {
        if (closed || busy || ancestors.size() >= 16
                || rows.stream().noneMatch(row -> row == selected && row.children())) return refused();
        return page(selected.provider(), selected.id(), null, () -> ancestors.add(selected));
    }

    synchronized CompletableFuture<Page> back() {
        if (closed || ancestors.isEmpty() || busy) return refused();
        int last = ancestors.size() - 1;
        return page(provider, last == 0 ? null : ancestors.get(last - 1).id(), null, () -> ancestors.remove(last));
    }

    synchronized CompletableFuture<Page> more() {
        if (closed || cursor == null || busy || usedCursors.size() >= 16) return refused();
        return page(provider, parent, cursor, null);
    }

    /** Explicitly replace the current scope from its head, including after a page error. */
    synchronized CompletableFuture<Page> refresh() {
        if (closed || provider == null || !leaseLive.getAsBoolean() || busy) return refused();
        return page(provider, parent, null, null);
    }

    private synchronized boolean current(long own) { return !closed && leaseLive.getAsBoolean() && own == generation; }

    synchronized <T> CompletableFuture<T> deliver(CompletableFuture<T> pending) {
        if (pending.isCompletedExceptionally()) return pending;
        long own = generation;
        return expose(pending.thenApplyAsync(value -> { requireCurrent(own); return value; }), own);
    }

    private <T> CompletableFuture<T> expose(CompletableFuture<T> settlement, long own) {
        var result = new CompletableFuture<T>() {
            private boolean decided;

            void publish(T value, Throwable error) {
                synchronized (LibraryBrowse.this) {
                    if (decided) return;
                    decided = true;
                }
                if (error == null) complete(value);
                else completeExceptionally(error);
            }

            @Override public boolean cancel(boolean interrupt) {
                synchronized (LibraryBrowse.this) {
                    if (decided || isDone()) return isCancelled();
                    decided = true;
                    if (current(own)) {
                        generation++;
                        clearPage(); // Keep scope for an explicit refresh, not the old cursor or rows.
                        if (busy) {
                            busy = false;
                            transport.cancel();
                        }
                    }
                }
                return super.cancel(false);
            }
        };
        settlement.whenComplete(result::publish);
        return result;
    }

    // A pane switch must call reset before using the same connection for new navigation.
    synchronized void reset() { generation++; clear(); transport.cancel(); }
    synchronized void close() { closed = true; audioDetail = false; generation++; clear(); }
    private void clear() {
        busy = false; providers = Collections.emptyList(); provider = null; parent = null;
        ancestors.clear(); clearPage();
    }
    private void clearPage() { rows = Collections.emptyList(); detailIds.clear(); cursor = null; usedCursors.clear(); seenIds.clear(); }

    private CompletableFuture<Page> page(String nextProvider, String nextParent, String after, Runnable navigate) {
        Request request = new Request(nextParent == null ? "library.roots" : "library.children",
                (nextParent == null ? "{\"providerId\":\"" + nextProvider : "{\"itemId\":\"" + nextParent) + "\""
                        + (after == null ? "}" : ",\"after\":\"" + after + "\"}"), nextProvider, nextParent, after);
        var reply = transport.send(request);
        if (reply == null) return refused();
        // Commit under the pane lock before observing even a synchronously settled reply.
        if (navigate != null) navigate.run();
        provider = nextProvider; parent = nextParent;
        if (after == null) clearPage(); else detailIds.clear();
        busy = true;
        long own = ++generation;
        return expose(reply.handle((value, error) -> {
            synchronized (this) {
                requireCurrent(own);
                busy = false;
                if (error != null) { clearPage(); throw new java.util.concurrent.CompletionException(error); }
                try { return acceptPage(request, value); }
                catch (IOException failure) {
                    // Keep the current scope for an explicit refresh, but retire its rows and cursor.
                    clearPage();
                    throw new java.util.concurrent.CompletionException(failure);
                }
            }
        }), own);
    }

    private Page acceptPage(Request request, Map<String, Object> result) throws IOException {
        if (request.parent == null) fields(result, "providerId", "items", "nextCursor");
        else {
            if (audioDetail) fields(result, "itemId", "providerId", "items", "nextCursor", "detailItemIds");
            else fields(result, "itemId", "providerId", "items", "nextCursor");
            if (!request.parent.equals(string(result.get("itemId"), REF))) throw bad(); }
        if (!request.provider.equals(string(result.get("providerId"), REF))) throw bad();
        String next = result.get("nextCursor") == null ? null : string(result.get("nextCursor"), CURSOR);
        if (next != null && (next.equals(request.after) || usedCursors.contains(next))) throw bad();
        ArrayList<Item> checked = new ArrayList<>();
        HashSet<String> ids = new HashSet<>();
        for (Object raw : list(result.get("items"), 32)) {
            Item item = decodeItem(obj(raw), request.provider);
            if (seenIds.contains(item.id()) || !ids.add(item.id())) throw bad();
            checked.add(item);
        }
        if (audioDetail && request.parent != null) {
            HashSet<String> eligible = new HashSet<>();
            for (Item item : checked) if (item.kind().equals("song")) eligible.add(item.id());
            boolean emby = providers.stream().anyMatch(p -> p.id().equals(request.provider) && p.kind().equals("emby"));
            for (Object raw : list(result.get("detailItemIds"), 32)) {
                String id = string(raw, REF);
                if (!emby || !eligible.contains(id) || !detailIds.add(id)) throw bad();
            }
        }
        if (request.after != null) usedCursors.add(request.after);
        seenIds.addAll(ids); rows = Collections.unmodifiableList(checked); cursor = next;
        return new Page(rows, cursor != null && usedCursors.size() < 16);
    }

    private static Item decodeItem(Map<String, Object> item, String provider) throws IOException {
        fields(item, "id", "providerId", "kind", "title", "subtitle", "durationMs", "artworkId", "children", "selection");
        String id = string(item.get("id"), REF);
        if (!provider.equals(string(item.get("providerId"), REF))) throw bad();
        String kind = string(item.get("kind"), "library|folder|collection|series|season|movie|album|artist|song|video|audiobook|podcast|episode|playlist|other");
        if (item.get("artworkId") != null) string(item.get("artworkId"), REF);
        feature(item.get("selection"));
        return new Item(id, provider, kind, text(item.get("title")), nullableText(item.get("subtitle"), 160),
                nullableNumber(item.get("durationMs"), 0, 9_007_199_254_740_991L), feature(item.get("children")));
    }

    private static AudioDetail decodeDetail(Item expected, Map<String, Object> result) throws IOException {
        fields(result, "kind", "item", "description", "resume", "chapters", "versions", "productionYear",
                "seriesTitle", "seasonNumber", "episodeNumber", "artists");
        string(result.get("kind"), "emby");
        var rawItem = obj(result.get("item"));
        Item item = decodeItem(rawItem, expected.provider());
        if (!item.id().equals(expected.id()) || !item.kind().equals("song")) throw bad();
        string(rawItem.get("children"), "unsupported"); string(rawItem.get("selection"), "unsupported");
        string(result.get("chapters"), "unsupported"); string(result.get("versions"), "unsupported");
        var resume = obj(result.get("resume")); fields(resume, "state"); string(resume.get("state"), "unavailable");
        List<String> artists = new ArrayList<>();
        for (Object raw : list(result.get("artists"), 16)) artists.add(text(raw));
        return new AudioDetail(item, nullableText(result.get("description"), 2048), nullableNumber(result.get("productionYear"), 1, 9999),
                nullableText(result.get("seriesTitle"), 160), nullableNumber(result.get("seasonNumber"), 0, 65535),
                nullableNumber(result.get("episodeNumber"), 0, 65535), Collections.unmodifiableList(artists));
    }

    private static Long nullableNumber(Object value, long min, long max) throws IOException {
        return value == null ? null : number(value, min, max);
    }

    private static String nullableText(Object value, int max) throws IOException { return value == null ? null : text(value, max); }

    private static List<Provider> decodeProviders(Map<String, Object> result) throws IOException {
        fields(result, "providers");
        List<Provider> out = new ArrayList<>(); HashSet<String> ids = new HashSet<>();
        for (Object raw : list(result.get("providers"), 16)) {
            var row = obj(raw); fields(row, "id", "kind", "label", "features");
            String id = string(row.get("id"), REF); if (!ids.add(id)) throw bad();
            var flags = obj(row.get("features")); fields(flags, "browse", "search", "continueListening", "artwork", "resolve");
            for (Object value : flags.values()) feature(value);
            out.add(new Provider(id, string(row.get("kind"), "emby|audiobookshelf"), text(row.get("label")), feature(flags.get("browse"))));
        }
        return Collections.unmodifiableList(out);
    }
    private static boolean feature(Object value) throws IOException { return string(value, FEATURES).equals("available"); }
    private static String text(Object value) throws IOException { return text(value, 160); }
    private static String text(Object value, int max) throws IOException {
        if (!(value instanceof String s) || s.isEmpty() || s.codePointCount(0, s.length()) > max) throw bad();
        return s.replaceAll("[\\p{Cc}\\p{Cf}]", "�");
    }
    private void requireCurrent(long own) {
        if (!current(own)) throw new java.util.concurrent.CancellationException();
    }
    private static <T> CompletableFuture<T> refused() {
        var result = new CompletableFuture<T>(); result.completeExceptionally(new IOException("Browse unavailable")); return result;
    }
    @FunctionalInterface private interface Check<T> { T get() throws IOException; }
    private <T> T checked(Check<T> operation) {
        try { return operation.get(); }
        catch (IOException failure) { clear(); throw new java.util.concurrent.CompletionException(failure); }
    }
}
