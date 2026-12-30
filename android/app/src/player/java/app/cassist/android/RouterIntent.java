package app.cassist.android;

import java.util.Collections;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;

/** Local-only scope of a router wish, captured at the tap, never reconstructed on reconnect. */
record RouterIntent(Scope scope, boolean silences, Scope makesSound) {
    record Scope(Set<String> players, Set<String> rooms) {
        static final Scope NONE = new Scope(Set.of(), Set.of());

        Scope {
            players = ids(players);
            rooms = ids(rooms);
        }

        private static Set<String> ids(Set<String> ids) {
            var copy = Set.copyOf(ids);
            for (String id : copy) if (!id(id)) throw new IllegalArgumentException("Missing router target");
            return copy;
        }

        boolean overlaps(Scope other) {
            return !Collections.disjoint(players, other.players) || !Collections.disjoint(rooms, other.rooms);
        }

        boolean covers(Scope other) { return players.containsAll(other.players) && rooms.containsAll(other.rooms); }
    }

    RouterIntent {
        if (scope == null || makesSound == null || scope.equals(Scope.NONE) || !scope.covers(makesSound)
                || silences && !makesSound.equals(Scope.NONE)) throw new IllegalArgumentException("Invalid router intent");
    }

    boolean overtakenBy(RouterIntent newer) {
        return scope.overlaps(silences ? newer.makesSound : newer.scope);
    }

    /** Direct targets are inferable. The caller supplies additional affected players/rooms from the observed graph. */
    static RouterIntent direct(String operation, Map<String, Object> body, Scope extra) {
        if (extra == null) throw new IllegalArgumentException("Missing router scope");
        if (body.containsKey("check") || body.containsKey("ask")) return null;
        if (operation.equals("transport") && body.get("action") instanceof String action) {
            boolean input = body.containsKey("input"), output = body.containsKey("output");
            if (input == output || !(body.get(input ? "input" : "output") instanceof String target) || !id(target)) return null;
            var scope = input ? new Scope(with(extra.players, target), extra.rooms) : new Scope(extra.players, with(extra.rooms, target));
            return switch (action) {
                case "stop", "pause", "cancel_preparing" -> new RouterIntent(scope, true, Scope.NONE);
                case "play", "resume", "next", "previous", "seek", "start_now" -> new RouterIntent(scope, false, scope);
                case "repeat", "shuffle", "sleep" -> new RouterIntent(scope, false, Scope.NONE);
                default -> null;
            };
        }
        int level = percent(body.get("percent"));
        if (operation.equals("output") && body.get("id") instanceof String target && id(target)
                && level >= 0 && !body.containsKey("correctionMs")) {
            var scope = new Scope(extra.players, with(extra.rooms, target));
            boolean up = !body.containsKey("onlyDown") && stepUp(body, target, scope, level);
            return new RouterIntent(scope, false, up ? scope : Scope.NONE);
        }
        return null;
    }

    private static boolean stepUp(Map<String, Object> body, String target, Scope scope, int level) {
        if (!(body.get("from") instanceof Map<?, ?> from) || from.isEmpty()
                || !(body.get("expect") instanceof Map<?, ?> expect) || !expect.containsKey(target)) return false;
        for (var entry : expect.entrySet()) if (!(entry.getKey() instanceof String key) || !id(key)
                || !(entry.getValue() instanceof String revision) || !id(revision)) return false;
        int loudest = -1;
        for (var entry : from.entrySet()) {
            int was = percent(entry.getValue());
            if (was < 0 || !scope.rooms.contains(entry.getKey()) || !expect.containsKey(entry.getKey())) return false;
            loudest = Math.max(loudest, was);
        }
        return level > loudest;
    }

    private static Set<String> with(Set<String> ids, String id) {
        if (ids.isEmpty()) return Set.of(id);
        if (ids.contains(id)) return ids;
        var all = new HashSet<>(ids);
        all.add(id);
        return all;
    }

    private static boolean id(String id) { return !id.isBlank() && !id.startsWith("ref:"); }

    private static int percent(Object value) {
        if (!(value instanceof Integer || value instanceof Long)) return -1;
        long number = ((Number) value).longValue();
        return number >= 0 && number <= 100 ? (int) number : -1;
    }
}
