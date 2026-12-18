package app.cassist.android;

import static app.cassist.android.WatchJson.*;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;

/** A single bounded browse pane on the foreground direct connection. No prefetch or stored refs. */
final class LibraryBrowse {
    private static final String REF = "[A-Za-z0-9_-]{22,43}";
    private static final String CURSOR = "[A-Za-z0-9_-]{1,128}";
    private static final String FEATURES = "[a-z][a-z0-9_]{0,63}";
    record Provider(String id, String kind, String label, boolean browse) {}
    record Item(String id, String provider, String kind, String title, String subtitle, Long durationMs, boolean children) {}
    record Page(List<Item> items, boolean more) {}
    record Request(String op, String body, String provider, String parent, String after) {}
    interface Transport { CompletableFuture<Map<String, Object>> send(Request request); void cancel(); }
    private final Transport transport;
    private boolean closed, busy;
    private long generation;
    private List<Provider> providers = Collections.emptyList();
    private List<Item> rows = Collections.emptyList();
    private String provider, parent, cursor;
    private final HashSet<String> usedCursors = new HashSet<>();
    private final HashSet<String> seenIds = new HashSet<>();
    private final ArrayList<Item> ancestors = new ArrayList<>();

    LibraryBrowse(Transport transport) { this.transport = transport; }

    synchronized CompletableFuture<List<Provider>> providers() {
        if (closed || busy) return refused();
        clear();
        busy = true;
        long own = ++generation;
        return transport.send(new Request("library.providers", "{}", null, null, null))
                .handle((value, error) -> {
                    synchronized (this) {
                        requireCurrent(own);
                        busy = false;
                        if (error != null) throw new java.util.concurrent.CompletionException(error);
                        providers = checked(() -> decodeProviders(value));
                        return providers;
                    }
                });
    }

    synchronized CompletableFuture<Page> roots(Provider selected) {
        if (closed || busy || providers.stream().noneMatch(row -> row == selected && row.browse())) return refused();
        ancestors.clear();
        return newPage(selected.id(), null);
    }

    synchronized CompletableFuture<Page> children(Item selected) {
        if (closed || busy || ancestors.size() >= 16
                || rows.stream().noneMatch(row -> row == selected && row.children())) return refused();
        ancestors.add(selected);
        return newPage(selected.provider(), selected.id());
    }

    synchronized CompletableFuture<Page> back() {
        if (closed || busy || ancestors.isEmpty()) return refused();
        ancestors.remove(ancestors.size() - 1);
        return newPage(provider, ancestors.isEmpty() ? null : ancestors.get(ancestors.size() - 1).id());
    }

    synchronized CompletableFuture<Page> more() {
        if (closed || busy || cursor == null || usedCursors.size() >= 16) return refused();
        return page(cursor);
    }

    // A pane switch must call reset before using the same connection for new navigation.
    synchronized void reset() { generation++; clear(); transport.cancel(); }
    synchronized void close() { closed = true; generation++; clear(); }
    private void clear() {
        busy = false; providers = Collections.emptyList(); provider = null; parent = null;
        ancestors.clear(); clearPage();
    }
    private void clearPage() { rows = Collections.emptyList(); cursor = null; usedCursors.clear(); seenIds.clear(); }

    private CompletableFuture<Page> newPage(String nextProvider, String nextParent) {
        provider = nextProvider; parent = nextParent; clearPage(); return page(null);
    }

    private CompletableFuture<Page> page(String after) {
        busy = true;
        long own = ++generation;
        Request request = new Request(parent == null ? "library.roots" : "library.children",
                (parent == null ? "{\"providerId\":\"" + provider : "{\"itemId\":\"" + parent) + "\""
                        + (after == null ? "}" : ",\"after\":\"" + after + "\"}"), provider, parent, after);
        return transport.send(request).handle((value, error) -> {
            synchronized (this) {
                requireCurrent(own);
                busy = false;
                if (error != null) { clearPage(); throw new java.util.concurrent.CompletionException(error); }
                return checked(() -> acceptPage(request, value));
            }
        });
    }

    private Page acceptPage(Request request, Map<String, Object> result) throws IOException {
        if (request.parent == null) fields(result, "providerId", "items", "nextCursor");
        else { fields(result, "itemId", "providerId", "items", "nextCursor");
            if (!request.parent.equals(string(result.get("itemId"), REF))) throw bad(); }
        if (!request.provider.equals(string(result.get("providerId"), REF))) throw bad();
        String next = result.get("nextCursor") == null ? null : string(result.get("nextCursor"), CURSOR);
        if (next != null && (next.equals(request.after) || usedCursors.contains(next))) throw bad();
        ArrayList<Item> checked = new ArrayList<>();
        HashSet<String> ids = new HashSet<>();
        for (Object raw : list(result.get("items"), 32)) {
            var item = obj(raw);
            fields(item, "id", "providerId", "kind", "title", "subtitle", "durationMs", "artworkId", "children", "selection");
            String id = string(item.get("id"), REF);
            if (seenIds.contains(id) || !ids.add(id) || !request.provider.equals(string(item.get("providerId"), REF))) throw bad();
            String kind = string(item.get("kind"), "library|folder|collection|series|season|movie|album|artist|song|video|audiobook|podcast|episode|playlist|other");
            if (item.get("artworkId") != null) string(item.get("artworkId"), REF);
            feature(item.get("selection"));
            checked.add(new Item(id, request.provider, kind, text(item.get("title")), item.get("subtitle") == null ? null : text(item.get("subtitle")),
                    item.get("durationMs") == null ? null : number(item.get("durationMs"), 0, 9_007_199_254_740_991L), feature(item.get("children"))));
        }
        if (request.after != null) usedCursors.add(request.after);
        seenIds.addAll(ids); rows = Collections.unmodifiableList(checked); cursor = next;
        return new Page(rows, cursor != null && usedCursors.size() < 16);
    }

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
    private static String text(Object value) throws IOException {
        if (!(value instanceof String s) || s.isEmpty() || s.codePointCount(0, s.length()) > 160) throw bad();
        return s.replaceAll("[\\p{Cc}\\p{Cf}]", "�");
    }
    private void requireCurrent(long own) { if (closed || own != generation) throw new java.util.concurrent.CancellationException(); }
    private static <T> CompletableFuture<T> refused() {
        var result = new CompletableFuture<T>(); result.completeExceptionally(new IOException("Browse unavailable")); return result;
    }
    @FunctionalInterface private interface Check<T> { T get() throws IOException; }
    private <T> T checked(Check<T> operation) {
        try { return operation.get(); }
        catch (IOException failure) { clear(); throw new java.util.concurrent.CompletionException(failure); }
    }
}
