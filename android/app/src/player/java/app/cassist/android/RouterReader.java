package app.cassist.android;

import java.io.IOException;
import java.util.Collections;
import java.util.EnumMap;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * What this phone knows of the router: its lists, and how messages change them. The rules are those of
 * api/router/reader.py, and the tests run the same shared examples. Without I/O and without threads.
 *
 * <p>An entry is a map that nobody changes: a change makes a new one, so a screen can compare entries
 * with == and draw only what is new. Unknown fields stay in it and do no harm.
 */
final class RouterReader {
    enum Kind {
        INPUTS("inputs"), BUSES("buses"), OUTPUTS("outputs"), GROUPS("groups"), ROUTES("routes");
        final String wire;
        Kind(String wire) { this.wire = wire; }
    }

    /** The message does not fit. The watch has to begin again, at most once in 5 seconds. */
    static final class Again extends IOException {
        private static final long serialVersionUID = 1;
        Again() { super("The message does not fit"); }
    }

    private static final WatchJson.Num ZERO = new WatchJson.Num("0"), TWO = new WatchJson.Num("2");
    private static final List<Object> SOUND = List.of("audio"), NONE = List.of();
    /** What a field means that is missing in a whole entry. One that can be null, and is not here, is null. */
    private static final Map<Kind, Map<String, Object>> USUAL = new EnumMap<>(Map.of(
            Kind.INPUTS, map("media", SOUND, "channels", TWO, "created", false, "createdBy", null, "removable", false, "temporary", false, "notOnDisk", false,
                    "reason", null, "forMs", null, "waitsFor", null, "startsInMs", null, "can", NONE, "whenUnheard", null, "pausedByStop", null, "lead", null, "duck", null, "player", null),
            Kind.BUSES, map("media", SOUND, "channels", TWO, "createdBy", null, "reason", null),
            Kind.OUTPUTS, map("media", SOUND, "channels", TWO, "available", true, "reason", null, "listeners", null, "members", null,
                    "volume", null, "volumeUnread", false, "can", NONE, "delayMs", null, "sync", null, "syncInSeconds", null, "exactSync", null, "stillHeard", null,
                    "correctionMs", ZERO, "correctionRange", null),
            Kind.GROUPS, map("outputs", NONE, "together", false, "volume", null, "createdBy", null),
            Kind.ROUTES, map("media", SOUND, "gain", ZERO, "mute", false, "fade", null, "reason", null, "notOnDisk", false)));
    private static final Map<String, Object> PLAYER = map("track", null, "queue", null, "tags", null, "preparing", null, "skipped", null, "sleep", null);
    /** Objects inside an entry always come whole. */
    private static final Map<String, Map<String, Object>> INSIDE = Map.of(
            "stillHeard", map("ms", null), "fade", map("to", null), "health", map("forMs", null, "message", null),
            "track", map("partOf", null, "positionMs", ZERO, "sampleAgeMs", ZERO, "durationMs", null, "skip", "track", "skipSeconds", new WatchJson.Num("30"),
                    "keepsPlace", false, "canGoBack", false, "placeBefore", null),
            "queue", map("truncated", false, "item", null, "revision", null),
            "modes", map("shuffle", false, "applies", false), "tags", map("title", null, "artist", null, "album", null),
            "preparing", map("percent", null, "error", null, "heldBy", null));

    private Map<Kind, Map<String, Map<String, Object>>> lists = empty();
    private String at, safe, instance;
    /** Of the last message of a watch, or -1. */
    private long sequence = -1;

    /** The entries of one list by their id, in the order in which they came. Nobody can change it. */
    Map<String, Map<String, Object>> list(Kind kind) { return lists.get(kind); }
    /** The last message. The next one must begin there. */
    String at() { return at; }
    /** From here the watch can go on after a break, or null. */
    String safe() { return safe; }

    /** What <code>watch</code> is asked with: from there, in that start of the engine, or everything. */
    Map<String, Object> from() { return safe == null || instance == null ? Map.of() : Map.of("at", safe, "engineInstance", instance); }

    void forget() {
        lists = empty();
        at = null;
        safe = null;
        instance = null;
        sequence = -1;
    }

    /** The answer of <code>watch</code>, which was asked with {@link #safe()} if there is one. */
    void begin(Map<String, Object> body) throws IOException {
        boolean resumed = yes(body, "resumed");
        if (resumed) at = safe; // Parts of a message that never ended do not count.
        else forget();
        if (body.get("engineInstance") instanceof String text) instance = text;
        take(body, !resumed);
    }

    /** An event, or an answer of <code>changes</code>. Changes nothing if it does not fit. */
    void take(Map<String, Object> body) throws IOException { take(body, false); }

    private void take(Map<String, Object> body, boolean first) throws IOException {
        if (yes(body, "resync")) throw new Again();
        String now = text(body, "at");
        if (!first) {
            // Only an answer without news may leave out where it begins.
            Object from = body.containsKey("from") ? body.get("from") : body.size() == 1 ? now : null;
            if (from == null || !from.equals(at)) throw new Again();
        }
        long number = body.containsKey("sequence") ? WatchJson.number(body.get("sequence"), 0, 0xffff_ffffL) : -1;
        if (!first && !yes(body, "resumed") && sequence >= 0 && number >= 0 && number != sequence + 1) throw new Again();
        var next = new EnumMap<Kind, Map<String, Map<String, Object>>>(lists);
        for (var kind : Kind.values()) {
            var gone = part(body, "removed", kind);
            var changed = part(body, "changed", kind);
            if (gone.isEmpty() && changed.isEmpty()) continue; // Most messages touch one list. The others stay as they are.
            var list = new LinkedHashMap<>(lists.get(kind));
            for (Object id : gone) list.remove(id);
            for (Object one : changed) {
                var entry = WatchJson.obj(one);
                String id = text(entry, "id");
                if (yes(entry, "whole")) list.put(id, whole(kind, entry));
                else if (list.containsKey(id)) list.put(id, merged(list.get(id), entry));
                else throw new Again();
            }
            next.put(kind, Collections.unmodifiableMap(list));
        }
        lists = next;
        at = now;
        sequence = number;
        if (!yes(body, "more")) safe = now;
    }

    private static Map<String, Object> whole(Kind kind, Map<String, Object> entry) throws IOException {
        // How healthy it is, is always said: its absence never means that all is well.
        if (kind == Kind.INPUTS || kind == Kind.OUTPUTS)
            if (!(entry.get("health") instanceof Map<?, ?> health) || !health.containsKey("state")) throw new Again();
        var result = new HashMap<>(USUAL.get(kind));
        for (var field : entry.entrySet())
            if (!field.getKey().equals("whole")) result.put(field.getKey(), filled(field.getKey(), field.getValue(), PLAYER));
        return Collections.unmodifiableMap(result);
    }

    private static Map<String, Object> merged(Map<String, Object> entry, Map<String, Object> change) throws IOException {
        var result = new HashMap<>(entry);
        for (var field : change.entrySet())
            result.put(field.getKey(), filled(field.getKey(), field.getValue(), entry.get("player") == null ? PLAYER : WatchJson.obj(entry.get("player"))));
        // An age counts from the message: without its field it is no longer known, not as before.
        if ((change.containsKey("state") || change.containsKey("reason")) && entry.containsKey("forMs") && !change.containsKey("forMs"))
            result.put("forMs", null);
        if (change.containsKey("state") && entry.containsKey("waitsFor")) { // Both belong to `starting`.
            result.put("waitsFor", change.get("waitsFor"));
            result.put("startsInMs", change.get("startsInMs"));
        }
        if (change.containsKey("sync") && !change.containsKey("syncInSeconds")) result.put("syncInSeconds", null);
        return Collections.unmodifiableMap(result);
    }

    private static Object filled(String name, Object value, Map<String, Object> player) throws IOException {
        if (value == null) return null;
        if (name.equals("player")) {
            var result = new HashMap<>(player);
            for (var field : WatchJson.obj(value).entrySet()) result.put(field.getKey(), filled(field.getKey(), field.getValue(), PLAYER));
            return Collections.unmodifiableMap(result);
        }
        if (!INSIDE.containsKey(name)) return value;
        var result = new HashMap<>(INSIDE.get(name));
        result.putAll(WatchJson.obj(value));
        return Collections.unmodifiableMap(result);
    }

    private static List<?> part(Map<String, Object> body, String name, Kind kind) throws IOException {
        Object lists = body.get(name);
        Object list = lists == null ? null : WatchJson.obj(lists).get(kind.wire);
        return list == null ? List.of() : WatchJson.list(list, WatchSocket.MAX_INPUT);
    }

    private static String text(Map<String, Object> body, String name) throws IOException {
        if (body.get(name) instanceof String text) return text;
        throw WatchJson.bad();
    }

    private static boolean yes(Map<String, Object> body, String name) { return Boolean.TRUE.equals(body.get(name)); }

    private static Map<Kind, Map<String, Map<String, Object>>> empty() {
        var result = new EnumMap<Kind, Map<String, Map<String, Object>>>(Kind.class);
        for (var kind : Kind.values()) result.put(kind, Map.of());
        return result;
    }

    private static Map<String, Object> map(Object... pairs) {
        var map = new HashMap<String, Object>(); // Map.of() takes no null.
        for (int i = 0; i < pairs.length; i += 2) map.put((String) pairs[i], pairs[i + 1]);
        return Collections.unmodifiableMap(map);
    }
}
